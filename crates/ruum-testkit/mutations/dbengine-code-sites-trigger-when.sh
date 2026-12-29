# A function in the WHEN of a trigger does not count as code that a write starts (T-573, card DB-GATE-2).
DESCRIPTION="the WHEN of a trigger is not read"
FILE="crates/ruum-dbengine/src/postgres/code_sites.rs"
PERL='s/select t\.tgrelid from pg_catalog\.pg_trigger t where t\.oid operator\(pg_catalog\.=\) u\.objid/select 1::pg_catalog.oid/'
TESTS="-p ruum-dbengine --lib -- postgres::tests::tenant_code::each_place_that_starts_a_function_is_found"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
