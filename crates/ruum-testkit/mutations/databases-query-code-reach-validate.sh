# A schema change that goes through the rows of a table runs the checks that the table has already
# (T-573, card DB-GATE-2).
DESCRIPTION="a change that moves no value starts no code"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/ && rows == RowCode::Nothing\)\s*\.then_some/).then_some/'
TESTS="-p ruum-core --lib databases::migrations::tests::an_agents_change_never_starts_a_function_beside_a_secret_on_postgres"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
