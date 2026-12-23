# A re-enable makes neither of its checks under the lock: the membership of the owner, and the reason of
# the pause (card TREE-1, AUTH-4). A paused agent of a person who was removed at the same moment gets
# live again. (One of the two is enough here; `agents-enable-after-return-postgres` breaks the other.)
DESCRIPTION="the Postgres agent store enables an agent of a person who left"
FILE="crates/ruum-core/src/agents/postgres.rs"
PERL='s/live_agent_of_guest\(&mut tx, ctx\.tenant, agent\.owner_id\)\.await\?;/live_agent_of_guest(&mut tx, ctx.tenant, agent.owner_id).await.unwrap_or(false);/; s/if now\.disabled_reason == Some\(DisabledReason::OwnerLeft\)/if now.disabled_reason == Some(DisabledReason::OwnerLeft) \&\& now.id != id/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::a_paused_agent_of_a_removed_person_stays_off -- --exact"
PLACEHOLDER=0
