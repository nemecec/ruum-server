# An agent's TRUNCATE with an option reaches the engine as a plain one (card A2W).
# Security rule: what runs is what the person saw: CASCADE and RESTART IDENTITY are refused.
DESCRIPTION="an agent's TRUNCATE drops its options"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/if agent_truncate && \(truncate != Some/if false \&\& (truncate != Some/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::engine_tests::an_agents_truncate_and_the_tables_of_an_approval_on_postgres -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
