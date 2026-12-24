# A lookup that waited for its turn does not look at the count again (card GATEWAY-LOAD). Security
# rule: a burst is stopped by the answers of its first lookups.
DESCRIPTION="the limit is not checked again after the wait for a turn"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/(are counted now\.\n        )self\.refuse_over\(kind, &lookup\.buckets\)\?;/$1/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
