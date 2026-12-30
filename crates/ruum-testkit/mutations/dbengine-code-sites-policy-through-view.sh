# A policy can start a function through a view that it reads (T-573, card DB-GATE-2).
DESCRIPTION="only a policy that calls a function itself counts"
FILE="crates/ruum-dbengine/src/postgres/code_sites.rs"
PERL='s/  select y\.polrelid, false from pg_catalog\.pg_policy y\n  union all\n//'
TESTS="-p ruum-dbengine --lib -- postgres::tests::tenant_code::each_place_that_starts_a_function_is_found"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
