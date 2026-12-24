# The bad tokens of calls to one app stop the calls to every other app (card GATEWAY-LOAD).
# Security rule: the calls of all apps leave through one address, so they count per called app;
# otherwise one workspace could stop the calls of another.
DESCRIPTION="app calls count per source only, not per called app"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/            app: Some\(app\),\n/            app: None,\n/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
