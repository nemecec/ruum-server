# An agent's CREATE TABLE ... LIKE asks for an approval that does not bind the defaults (card A2W, review).
# Security rule: an approval shows and binds what the statement does.
DESCRIPTION="a new table takes defaults that nobody saw"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/if rules::copies_defaults\(engine, &sql\) \{/if false {/'
TESTS="-p ruum-core --lib databases::query::agent_statements::tests::a_table_that_takes_defaults_goes_through_a_migration -- --exact"
PLACEHOLDER=0
