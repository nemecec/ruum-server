# The lists show rows of another tenant (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the lists show rows of another tenant"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/where s\.tenant_id = \$1 and s\.app_node_id/where \$1::uuid is not null and s.app_node_id/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
