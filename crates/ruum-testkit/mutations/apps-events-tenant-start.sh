# A delivery of another tenant is started (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a delivery of another tenant is started"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/where d\.tenant_id \= \$1 and d\.id \= \$2 and d\.subscription_id \= \$3 and d\.claim_id \= \$4( \\\s+and d\.state = .leased. and d\.started_at is null)/where \$1::uuid is not null and d.id = \$2 and d.subscription_id = \$3 and d.claim_id = \$4$1/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
