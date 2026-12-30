# Postgres reads the checks of a table for SET NOT NULL.
# (T-573, card DB-GATE-2).
DESCRIPTION="SET NOT NULL counts as harmless"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/AlterColumnOperation::SetNotNull => Own/AlterColumnOperation::SetNotNull => Nothing/'
TESTS="-p ruum-core --lib databases::migrations::tests::an_agents_change_never_starts_a_function_beside_a_secret_on_postgres"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
