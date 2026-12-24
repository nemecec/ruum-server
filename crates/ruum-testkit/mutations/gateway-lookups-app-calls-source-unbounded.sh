# The checks of one source for many called apps have no bound together (card GATEWAY-LOAD, independent
# Kimi review, finding 2). Security rule: bad tokens for many apps do not take the core from others.
DESCRIPTION="the app calls of one source have a bound for each called app only"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/map\(\|b\| \(b, c\.app_calls_of_source_at_once\)\)/map(|b| (b, 1_000_000usize.max(c.app_calls_of_source_at_once)))/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
