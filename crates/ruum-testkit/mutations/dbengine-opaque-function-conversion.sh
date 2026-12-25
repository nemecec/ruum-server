CARD="DB-CLASSES"
DESCRIPTION="A new conversion does not change the definition hash of a column that reaches a string body"
FILE="crates/ruum-dbengine/src/postgres/depends.rs"
PERL='s/from pg_conversion n where/from pg_conversion n where false and/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::a_string_body_function_tracks_changes_in_its_schema -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
