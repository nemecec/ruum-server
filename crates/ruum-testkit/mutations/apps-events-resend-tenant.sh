# What one space sends again counts for another space (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="what one space sends again counts for another space"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/(set resend_at = \$3, resend_count = \$4 \\\n\s*where )tenant_id = \$1/${1}\$1::uuid is not null/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
