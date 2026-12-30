# A lease of another tenant is ended (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a lease of another tenant is ended"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/from app_event_deliveries \\\n         where tenant_id \= \$1 and id \= \$2 and subscription_id \= \$3 and claim_id \= \$4/from app_event_deliveries \\\n         where \$1::uuid is not null and id = \$2 and subscription_id = \$3 and claim_id = \$4/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
