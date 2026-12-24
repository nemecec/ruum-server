# The same unknown value is looked up without end (card GATEWAY-LOAD, backlog G1A-3). Security rule:
# all lookups of values that are not valid have a bound.
DESCRIPTION="repeated lookups of one unknown value have no bound"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/ \|\| c\.lookups >= limit\.saturating_mul\(REPEATS\);/;/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
