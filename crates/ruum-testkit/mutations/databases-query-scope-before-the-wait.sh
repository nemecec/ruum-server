# The scope of the agent is not read again before an approval is taken (card A2W).
# Security rule: a narrower scope holds for a request that waits.
DESCRIPTION="an approved statement runs with a scope that ended during the wait"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/if !same \{/if !same \&\& false {/'
TESTS="-p ruum-core --lib databases::query::tests::an_approval_holds_only_while_every_right_and_the_tables_hold -- --exact"
PLACEHOLDER=0
