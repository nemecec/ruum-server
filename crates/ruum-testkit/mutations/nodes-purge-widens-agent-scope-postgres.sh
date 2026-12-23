# A purge sets the scope of an agent to null, which is the whole tenant (Postgres store; card
# FILES-SAFE, AUTHZ-6). Rule: a purge never widens the rights of an agent.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a purge clears the scope of the agents inside the folder"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/for \(agent, name, folder\) in scoped \{/for (agent, name, folder) in scoped { sqlx::query("update agents set scope_subtree = null where scope_subtree is not null").execute(\&mut *t.tx).await?;/'
TESTS="-p ruum-core --lib nodes::conformance::an_agent_scope_does_not_stop_a_purge -- --exact"
PLACEHOLDER=0
