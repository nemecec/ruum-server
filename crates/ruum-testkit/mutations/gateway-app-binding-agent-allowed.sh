# The app gateway accepts an app_binding token that carries an agent (card B-3b; review of B-3b,
# required change 4). Security rule: an agent's delegation never reaches another app.
DESCRIPTION="gateway app_binding check accepts a token with an agent"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/\|\| bt\.agent\.is_some\(\)/|| false/'
TESTS="-p ruum-gateway --test t6_world an_app_binding_token_that_carries_an_agent_is_refused -- --exact"
PLACEHOLDER=0
