# A delivery of another tenant is read by its lease (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a delivery of another tenant is read by its lease"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/(d\.lease_until <= clock_timestamp\(\) as expired.*?)where d\.tenant_id = \$1 and d\.id = \$2/$1where \$1::uuid is not null and d.id = \$2/s'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
