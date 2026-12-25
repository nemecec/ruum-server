CARD="DB-CLASSES"
DESCRIPTION="A new check of a domain does not change the definition hash of a column that reaches a string body"
FILE="crates/ruum-dbengine/src/postgres/depends.rs"
PERL='s/on t\.oid = k\.contypid\n/on t.oid = k.contypid and false\n/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::a_body_that_catches_a_check_tracks_the_check -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
