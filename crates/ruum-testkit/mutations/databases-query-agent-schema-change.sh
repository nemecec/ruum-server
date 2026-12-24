# An agent's schema change through queryDatabase runs without an approval (card A2W).
# Security rule: schema changes of an agent never run without a person's approval.
DESCRIPTION="an agent's schema change through queryDatabase skips the approval"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/let mut needs_approval = is_agent && schema_change;/let mut needs_approval = false;/'
TESTS="-p ruum-core --lib databases::query::tests::agent_statement_approvals_follow_every_rule -- --exact"
PLACEHOLDER=0
