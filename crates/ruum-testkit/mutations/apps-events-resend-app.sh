# An action finds the subscription of another app (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an action finds the subscription of another app"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/(clock_timestamp\(\) as now.{1,120}id = \$2 and )app_node_id = \$3( \\\n\s*for no key update)/$1\$3::uuid is not null$2/s'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::lists -- --exact"
PLACEHOLDER=0
