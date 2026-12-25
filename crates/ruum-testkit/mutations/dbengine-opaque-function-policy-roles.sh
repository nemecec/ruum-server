CARD="DB-CLASSES"
DESCRIPTION="Another role of a policy does not change the definition hash of a column that reaches a string body"
FILE="crates/ruum-dbengine/src/postgres/depends.rs"
PERL='s/coalesce\(g\.rolname::text, \x27\x27\)/(o = 0)::text/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::a_string_body_function_tracks_changes_in_its_schema -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
