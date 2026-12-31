# The subscriptions of an app are read over all tenants (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the subscriptions of an app are read over all tenants"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/where s\.tenant_id = \$1 and s\.state = \x27active\x27 \\\n(\s+)and \(s\.app_node_id/where \$1::uuid is not null and s.state = \x27active\x27 \\\n$1and (s.app_node_id/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
