# An IPv6 network may have several times the lookups at once of one address (card GATEWAY-LOAD, Kimi
# review, finding 4). Security rule: one client never has all connections of the database pool.
DESCRIPTION="the lookups at once of an IPv6 /48 grow with its allowance"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/turn\(\*bucket, \*at_once, left\)/turn(*bucket, if Some(bucket.1) == source.network { *at_once * NETWORK_FACTOR as usize } else { *at_once }, left)/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
