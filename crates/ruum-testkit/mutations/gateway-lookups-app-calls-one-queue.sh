# The checks of calls to one app take the turns of the calls to every other app (card GATEWAY-LOAD).
# Security rule: the calls of all apps leave through one address, so they wait per called app;
# otherwise one workspace could stop the calls of another.
DESCRIPTION="app calls wait per source only, not per called app"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/let scope = lookup\.value\.called;/let scope = None;/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
