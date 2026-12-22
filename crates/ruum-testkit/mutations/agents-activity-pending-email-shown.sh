# Card PRIV-1 (PV-1, review). Security rule: the activity of an agent gives a grant entry without the
# address to a caller who may not see the emails of the grantees.
DESCRIPTION="listAgentActivity shows the address of a pending grantee to a guest"
FILE="crates/ruum-api/src/routes/agents.rs"
PERL='s/page\.items = feed::entries_for_caller\(&state\.services, &ctx, page\.items\)\.await\?;/let _ = feed::entries_for_caller;/'
TESTS="-p ruum-testkit --test names"
PLACEHOLDER=0
