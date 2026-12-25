CARD="DB-CLASSES"
DESCRIPTION="A changed cast does not change the definition hash of a column that reaches a string body"
FILE="crates/ruum-dbengine/src/postgres/depends.rs"
PERL='s/from pg_cast c where c\.oid >= 16384/from pg_cast c where false/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::a_string_body_function_tracks_changes_in_its_schema -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
