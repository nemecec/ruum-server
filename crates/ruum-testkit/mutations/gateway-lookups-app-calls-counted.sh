# Bad tokens of calling apps count (card GATEWAY-LOAD, Kimi review 2, finding 7). Security rule: the
# calls of all apps leave through one address and a bad token can name any caller, so with a count
# one app could lock out the calls of another.
DESCRIPTION="bad tokens of calling apps refuse the good ones"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/Kind::AppCall => None,/Kind::AppCall => Some(120),/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
