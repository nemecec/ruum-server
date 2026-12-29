# An agent's change can call a function that the database had before beside a secret column (T-573, card DB-GATE-2).
DESCRIPTION="a function called by name is not seen"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/\.any\(\|f\| called\.contains\(&f\.to_lowercase\(\)\)\)/.any(|f| f.is_empty())/'
TESTS="-p ruum-core --lib databases::migrations::tests::an_agents_change_never_starts_a_function_beside_a_secret_on_postgres"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
