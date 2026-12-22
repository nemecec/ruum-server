# The usage sums of a tenant forget their tenant filter (card I-8). Security rule: every query
# filters by tenant, also where row-level security would stop it.
DESCRIPTION="the usage sums read every tenant's counters"
FILE="crates/ruum-core/src/usage/postgres.rs"
PERL='s/from app_usage_hours where tenant_id = \$1 and hour >= \$2 and hour < \$3 group by meter/from app_usage_hours where \$1::uuid is not null and hour >= \$2 and hour < \$3 group by meter/'
TESTS="-p ruum-core --lib usage::store_tests::postgres_keeps_tenants_apart_twice -- --exact"
PLACEHOLDER=0
