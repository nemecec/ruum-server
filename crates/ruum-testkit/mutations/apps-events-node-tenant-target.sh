# A tenant learns the folder of the subscription of another one (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a tenant learns the folder of the subscription of another one"
FILE="crates/ruum-core/src/apps/events/postgres/nodes.rs"
PERL='s/where tenant_id = \$1 and id = \$2 and app_node_id = \$3 and source/where \$1::uuid is not null and id = \$2 and app_node_id = \$3 and source/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
