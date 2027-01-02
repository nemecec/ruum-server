# A tenant counts the subscriptions of another one (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a tenant counts the subscriptions of another one"
FILE="crates/ruum-core/src/apps/events/postgres/nodes.rs"
PERL='s/(select count\(\*\) from app_event_subscriptions where )tenant_id = \$1 /$1\$1::uuid is not null /'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
