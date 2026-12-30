# The default of a domain can read rows through a built-in function that takes a query as text (T-573,
# card DB-GATE-2).
DESCRIPTION="the default of a domain is not looked at"
FILE="crates/ruum-dbengine/src/postgres/code_sites.rs"
PERL='s/pg_get_expr\(y\.typdefaultbin, 0::pg_catalog\.oid\)/pg_get_expr(null, 0::pg_catalog.oid)/'
TESTS="-p ruum-dbengine --lib -- postgres::tests::tenant_code::each_place_that_starts_a_function_is_found"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
