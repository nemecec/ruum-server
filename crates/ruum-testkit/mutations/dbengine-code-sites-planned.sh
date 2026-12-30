# A query over a table can start the function of an index or a check while Postgres plans it.
# (T-573, card DB-GATE-2).
DESCRIPTION="no code counts for the plan of a query"
FILE="crates/ruum-dbengine/src/postgres/code_sites.rs"
PERL='s/if r\.get\("planned"\)/if false \&\& r.get("planned")/'
TESTS="-p ruum-dbengine --lib -- postgres::tests::tenant_code::each_place_that_starts_a_function_is_found"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
