# Rule: IPv6 rate limits also enforce a /48 network bucket at NETWORK_FACTOR times the host limit.
DESCRIPTION="API rate limiter skips the IPv6 /48 network bucket"
FILE="crates/ruum-api/src/limits.rs"
PERL='s/let net_bucket = bucket\(ip, Prefix::Network\);/let net_bucket: Option<AddressBucket> = None;/'
TESTS="-p ruum-api --lib limits::tests::ipv6_slash64_and_slash48_buckets_are_enforced -- --exact"
PLACEHOLDER=0
