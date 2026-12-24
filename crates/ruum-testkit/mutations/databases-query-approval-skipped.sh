# queryDatabase does not take the approval that the agent names (card A2W).
# Security rule: an approval works once, for exactly that statement, its parameters, that agent and
# that database, within 15 minutes.
DESCRIPTION="queryDatabase runs the statement without taking the approval"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/let taken = svc\s*\.take_statement\(ctx, &row, approval_id, &req\.sql, &req\.params, &schema\)\s*\.await;/let taken: Result<()> = Ok(());/'
TESTS="-p ruum-core --lib databases::query::tests::agent_statement_approvals_follow_every_rule -- --exact"
PLACEHOLDER=0
