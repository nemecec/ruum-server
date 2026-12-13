# An app-to-app delegation that carries an agent is allowed at the internal gateway and in
# issueBindingToken (card B-3b; review of B-3b, required change 4). Security rule: the next app's
# Ruum-User has no place for the agent, so an agent's delegation never reaches another app
# (agents use live apps only with S1).
DESCRIPTION="internal gateway and issueBindingToken accept a delegation with an agent"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/\|\| d\.agent\.is_some\(\)/|| false/'
TESTS="-p ruum-runtime-api --test t6_world a_delegation_that_carries_an_agent_never_calls_another_app"
PLACEHOLDER=0
