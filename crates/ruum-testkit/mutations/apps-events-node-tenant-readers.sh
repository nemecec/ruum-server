# A tenant reads the subscriptions of another one (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a tenant reads the subscriptions of another one"
FILE="crates/ruum-core/src/apps/events/postgres/nodes.rs"
PERL='s/where s\.tenant_id = \$1 and s\.source = (.)node\1/where \$1::uuid is not null and s.source = $1node$1/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
