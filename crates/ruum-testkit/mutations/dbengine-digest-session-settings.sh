CARD="DB-CLASSES"
DESCRIPTION="The settings of the session change the definition hash of a computed column"
FILE="crates/ruum-dbengine/src/postgres/depends.rs"
PERL='s/if old != value \{/if old != value \&\& name == "search_path" {/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::the_digest_of_a_schema_is_the_same_everywhere -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
