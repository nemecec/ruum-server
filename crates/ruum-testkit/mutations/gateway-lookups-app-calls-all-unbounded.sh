# The checks of app calls of many sources have no bound together (card GATEWAY-LOAD, independent Kimi
# review, finding 2). Security rule: bad tokens from many addresses do not take the core from others.
DESCRIPTION="the app calls of all sources have no bound in a replica"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/Scope::Everybody\), c\.app_calls_at_once\)/Scope::Everybody), 1_000_000usize.max(c.app_calls_at_once))/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
