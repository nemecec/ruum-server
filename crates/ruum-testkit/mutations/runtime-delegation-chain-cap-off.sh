# Delegation chain length cap (3 hops) is disabled in exchangeAppUserToken (card B-3b + G-3).
# Security rule (design 9.10, user-token.schema.json maxItems: 3): a 4th hop must be refused 403.
DESCRIPTION="delegation chain 3-hop cap is disabled in exchange"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/let can_add_hop = q\.chain\.len\(\) < MAX_DELEGATION_HOPS;/let can_add_hop = true;/'
TESTS="-p ruum-runtime-api --test t6_world"
PLACEHOLDER=0
