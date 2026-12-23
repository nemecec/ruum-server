# queryDatabase skips take_statement when approval_id is supplied (card A-2W).
# Security rule: an approval works once, for exactly that statement, parameters, agent and database, within 15 minutes.
DESCRIPTION="queryDatabase skips take_statement when approval_id is present"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/svc\.take_statement\(ctx, &row, approval_id, &req\.sql, &req\.params\)\s*\.await\?/let _ = (ctx, &row, approval_id, &req.sql, &req.params)/'
TESTS="-p ruum-core --lib databases::query::tests::agent_statement_approvals_follow_every_rule -- --exact"
PLACEHOLDER=0
