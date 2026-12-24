# The rights of an approved statement are read before the wait for the database only (card A2W).
# Security rule: a grant that ended before the statement runs allows nothing.
DESCRIPTION="an approved statement runs with a grant that ended during the wait"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/let now = agent_access\(svc, ctx, id, t\.row\.as_ref\(\), mode, public_url\)\.await\?;/let now = AgentAccess { kind, grant_id: trace.grant_id };/'
TESTS="-p ruum-core --lib databases::query::tests::an_approval_holds_only_while_every_right_and_the_tables_hold -- --exact"
PLACEHOLDER=0
