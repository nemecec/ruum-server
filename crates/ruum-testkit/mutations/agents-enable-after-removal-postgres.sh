# A re-enable does not need a membership of the owner under the lock (card TREE-1, AUTH-4): a paused
# agent of a person who was removed at the same moment gets live again.
DESCRIPTION="the Postgres agent store enables an agent of a person who left"
FILE="crates/ruum-core/src/agents/postgres.rs"
PERL='s/live_agent_of_guest\(&mut tx, ctx\.tenant, agent\.owner_id\)\.await\?;/live_agent_of_guest(&mut tx, ctx.tenant, agent.owner_id).await.unwrap_or(false);/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::a_paused_agent_of_a_removed_person_stays_off -- --exact"
PLACEHOLDER=0
