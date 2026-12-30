# Rule: IPv6 rate limits also count the /48 network, at NETWORK_FACTOR times the host limit.
DESCRIPTION="API rate limiter skips the IPv6 /48 network bucket"
FILE="crates/ruum-api/src/limits.rs"
PERL='s/let network = bucket\(ip, Prefix::Network\)\.map/let network = None::<AddressBucket>.map/'
TESTS="-p ruum-api --lib limits::tests::ipv6_slash64_and_slash48_buckets_are_enforced -- --exact"
PLACEHOLDER=0
