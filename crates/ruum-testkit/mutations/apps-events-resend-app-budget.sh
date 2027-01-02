# What one app sends again counts for the other apps of its space (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="what one app sends again counts for the other apps of its space"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/(set resend_at = \$3, resend_count = \$4 \\\n\s*where tenant_id = \$1 and )app_node_id = \$2/${1}\$2::uuid is not null/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::one_app_does_not_use_up_the_space -- --exact"
PLACEHOLDER=0
