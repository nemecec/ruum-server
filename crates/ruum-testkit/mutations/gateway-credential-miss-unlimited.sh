# Uncached session cookies and bearer JWTs reach the core without any per-source rate limit
# (card GATEWAY-LOAD, backlog G1A-3). Security rule: a flood of random cookies or bearers from
# one source stops before the core is asked.
DESCRIPTION="uncached credential lookups skip the per-source miss rate limit"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/(self\.credential_misses\.hit\(\n\s*source,\n\s*)self\.config\.credential_miss_per_source,/${1}u32::MAX,/'
TESTS="-p ruum-gateway --test gateway_load"
PLACEHOLDER=0
