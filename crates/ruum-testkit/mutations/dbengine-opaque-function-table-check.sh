CARD="DB-CLASSES"
DESCRIPTION="A new constraint of a table does not change the definition hash of a column that reaches a string body"
FILE="crates/ruum-dbengine/src/postgres/depends.rs"
PERL='s/on c\.oid = k\.conrelid\n/on c.oid = k.conrelid and false\n/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::a_string_body_function_tracks_changes_in_its_schema -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
