# A publish finds the app of another tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a publish finds the app of another tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/\"select 1 from apps where tenant_id \= \$1 and node_id \= \$2 for key share\"/"select 1 from apps where \$1::uuid is not null and node_id = \$2 for key share"/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
