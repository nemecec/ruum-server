# A refresh locks the grant before the agent (card IDEMP-1, AUTH-7). Rule: one lock order, so a
# disable of an agent never loses a deadlock against a client that refreshes. Needs DATABASE_URL.
DESCRIPTION="a refresh does not lock the agent first"
FILE="crates/ruum-core/src/agents/postgres.rs"
PERL='s/if let Some\(\(tenant, agent_id\)\) = holder \{\n\s*lock_agent\(&mut tx, tenant, agent_id\)\.await\?;/if let Some((tenant, agent_id)) = holder {\n let _ = (tenant, agent_id);/'
TESTS="-p ruum-core --lib agents::tests::a_disable_never_deadlocks_with_a_token_request -- --exact"
PLACEHOLDER=0
