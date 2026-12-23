# A new agent does not need a membership of its owner under the lock (card TREE-1, AUTH-4): a
# person who was just removed gets a live agent.
DESCRIPTION="the Postgres agent store registers an agent of a person who left"
FILE="crates/ruum-core/src/agents/postgres.rs"
PERL='s/let guest = live_agent_of_guest\(conn, t, owner\)\.await\?;/let guest = live_agent_of_guest(conn, t, owner).await.unwrap_or(false);/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::a_removed_person_gets_no_live_agent -- --exact"
PLACEHOLDER=0
