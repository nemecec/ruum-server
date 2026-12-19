# A re-enabled agent does not count against the agent limit (Postgres store; card PLAN-2,
# backlog T-315). Rule: disable, register and re-enable never put a space over its agent limit,
# also after a smaller plan.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres agent store re-enables an agent without the limit check"
FILE="crates/ruum-core/src/agents/postgres.rs"
PERL='s/check_agent_room\(&mut tx, ctx\.tenant, agent\.owner_id, plan, guest\)\.await\?;/let _ = (plan, guest);/'
TESTS="-p ruum-core --lib agents::tests::postgres_impl::reenabling_counts_against_the_agent_limit -- --exact"
PLACEHOLDER=0
