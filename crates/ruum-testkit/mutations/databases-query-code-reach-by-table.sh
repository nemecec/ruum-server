# An agent's change can start a function through a trigger or a default beside a secret column
# (T-573, card DB-GATE-2).
DESCRIPTION="a trigger or a default of a reached table is not seen"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/sites\.relations\.contains\(&oid\)/oid == 0/'
TESTS="-p ruum-core --lib databases::migrations::tests::an_agents_change_never_starts_a_function_beside_a_secret_on_postgres"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
