# The row count of a request reads as the owner (card A2W).
# Security rule: the count reads through the lens of the agent.
DESCRIPTION="estimate_rows reads as the owner"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/RoleRef::new\(db\.clone\(\), read_kind\)/RoleRef::new(db.clone(), { let _ = read_kind; RoleKind::Owner })/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::engine_tests::an_agents_truncate_and_the_tables_of_an_approval_on_postgres -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
