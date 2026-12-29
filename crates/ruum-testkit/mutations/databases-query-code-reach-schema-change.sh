# A schema change of an agent through the query API is not checked for functions that the database
# had before (T-573, card DB-GATE-2).
DESCRIPTION="the query API does not check what code a schema change starts"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/if schema_change \{\n(\s+\/\/ Before a person is asked, and again)/if false {\n$1/'
TESTS="-p ruum-core --lib databases::migrations::tests::an_agents_change_never_starts_a_function_beside_a_secret_on_postgres"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
