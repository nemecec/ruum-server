# An IPv6 network may have several times the lookups at once of one address (card GATEWAY-LOAD, Kimi
# review, finding 4). Security rule: one client never has all connections of the database pool.
DESCRIPTION="the lookups at once of an IPv6 /48 grow with its allowance"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/for \(bucket, _\) in &buckets \{\n(.*?)turn\(\*bucket, at_once, left\)/for (bucket, factor) in \&buckets {\n$1turn(*bucket, at_once * *factor as usize, left)/s'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
