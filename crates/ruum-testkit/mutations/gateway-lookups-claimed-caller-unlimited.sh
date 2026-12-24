# A token that only names a calling app which was valid passes the limit (card GATEWAY-LOAD, Kimi
# review, finding 1). Security rule: the name in a token is not proven, so it is another count, never
# a way past the limit.
DESCRIPTION="bad tokens with the name of a good calling app have no limit"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/Some\(\(_, caller\)\) if known\(&caller\) => Some\(caller\),/Some((_, caller)) if known(\&caller) => return Ok(lookup),/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
