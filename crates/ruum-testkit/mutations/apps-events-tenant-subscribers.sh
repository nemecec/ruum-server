# The apps with subscriptions are read over all tenants (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the apps with subscriptions are read over all tenants"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/where tenant_id = \$1 and \(\$2::uuid is null or app_node_id > \$2\)/where \$1::uuid is not null and (\$2::uuid is null or app_node_id > \$2)/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
