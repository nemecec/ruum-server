# An agent copies a secret column with a schema change (card A2W, review).
# Security rule: a secret column never gets a place or a name without a class.
DESCRIPTION="a schema change that copies a secret asks a person"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/if !classes\.has_secret\(None\) \{/if true {/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::engine_tests::an_agents_schema_change_never_moves_a_secret_on_postgres -- --exact"
PLACEHOLDER=0
