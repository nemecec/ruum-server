# Rule: IPv6 rate-limit host buckets group addresses by /64 prefix.
DESCRIPTION="shared address host bucket uses IPv6 /128 instead of /64"
FILE="crates/ruum-core/src/address.rs"
PERL='s/mask_v6\(v6, 64\)/mask_v6(v6, 128)/'
TESTS="-p ruum-api --lib limits::tests::ipv6_slash64_and_slash48_buckets_are_enforced -- --exact"
PLACEHOLDER=0
