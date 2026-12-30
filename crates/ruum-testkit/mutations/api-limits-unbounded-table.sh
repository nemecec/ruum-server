# Rule: API RateLimiter caps live window entries and fails closed when full.
DESCRIPTION="API RateLimiter allows unbounded window map growth"
FILE="crates/ruum-api/src/limits.rs"
PERL='s/if st\.windows\.len\(\) \+ needed > st\.max_windows \{\n(\s+)return Some\(PRUNE_EVERY\.as_secs\(\)\.max\(1\)\);/if false \&\& st.windows.len() + needed > st.max_windows {\n${1}return Some(PRUNE_EVERY.as_secs().max(1));/'
TESTS="-p ruum-api --lib limits::tests::rate_limiter_table_stays_bounded_at_capacity -- --exact"
PLACEHOLDER=0
