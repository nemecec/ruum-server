# A re-enable does not read the agent again under the lock (Kimi, TREE1-AUTH-1): an agent whose owner
# left gets live again when the owner comes back by an invitation at the same moment.
DESCRIPTION="the Postgres agent store enables an agent whose owner left and came back"
FILE="crates/ruum-core/src/agents/postgres.rs"
PERL='s/if now\.disabled_reason == Some\(DisabledReason::OwnerLeft\)/if now.disabled_reason == Some(DisabledReason::OwnerLeft) \&\& now.id != id/'
TESTS="-p ruum-core --lib tenants::tests::a_resume_after_a_return_stays_refused -- --exact"
PLACEHOLDER=0
