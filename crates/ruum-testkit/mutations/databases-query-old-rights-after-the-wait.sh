# The last check of the agent reads the rights as they were when the request came.
# Security rule: a right that ended before the statement runs allows nothing, also when another
# server applied the end during the wait (decision 0002-4; integration of run 48).
DESCRIPTION="the agent of an approved statement is checked against old relationships"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/svc\.fresh_rights\(ctx\.tenant\)\.await\?;//'
TESTS="-p ruum-core --lib databases::query::tests::the_checks_after_the_wait_read_the_newest_rights -- --exact"
PLACEHOLDER=0
