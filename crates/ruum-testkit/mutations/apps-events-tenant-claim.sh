# A claim leases the delivery of another tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a claim leases the delivery of another tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/make_interval\(secs \=\> \$5\) \\\n             where tenant_id \= \$1 and id \= \(\{which\}/make_interval(secs => \$5) \\\n             where \$1::uuid is not null and id = ({which}/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
