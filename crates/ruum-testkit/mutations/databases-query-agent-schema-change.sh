# An agent's schema change through queryDatabase runs without an approval (card A-2W).
# Security rule: schema changes of an agent through queryDatabase never run without a person's approval.
DESCRIPTION="an agent schema change through queryDatabase skips approval"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/if is_agent && statement == rules::StatementKind::SchemaChange \{/if false {/'
TESTS="-p ruum-core --lib databases::query::tests::agent_statement_approvals_follow_every_rule -- --exact"
PLACEHOLDER=0
