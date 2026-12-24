# A lookup whose client hangs up counts nowhere (card GATEWAY-LOAD, Kimi review, finding 2). Security
# rule: a client cannot ask and hang up without end.
DESCRIPTION="a lookup of a request that ended early is not counted"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/if !self\.turns\.is_empty\(\) && !self\.buckets\.is_empty\(\) \{/if false {/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
