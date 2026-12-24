CARD="DB-CLASSES"
DESCRIPTION="An opaque function keeps its definition hash after an indirect change"
FILE="crates/ruum-dbengine/src/postgres/depends.rs"
PERL='s/and p\.prosqlbody is null\n\)/and false and p.prosqlbody is null\n)/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::an_opaque_function_tracks_changes_in_its_namespace -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
