# The role is not checked again before an approval is taken (card A2W).
# Security rule: a role that ended before the statement runs allows nothing.
DESCRIPTION="an approved statement runs with a role that ended during the wait"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/authz::require\(&\*d\.authz, &\*d\.nodes, ctx, row\.node_id, needed\)\.await\?;//'
TESTS="-p ruum-core --lib databases::query::tests::an_approval_holds_only_while_every_right_and_the_tables_hold -- --exact"
PLACEHOLDER=0
