# The idempotency key is looked up in all tenants (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the idempotency key is looked up in all tenants"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/from app_events where tenant_id \= \$1 and source_app_id \= \$2 and key_hash \= \$3/from app_events where \$1::uuid is not null and source_app_id = \$2 and key_hash = \$3/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
