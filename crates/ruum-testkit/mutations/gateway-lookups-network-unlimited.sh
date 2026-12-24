# An IPv6 network has no limit of its own (card GATEWAY-LOAD, backlog G1A-3). Security rule: a client
# with a whole /48 counts as one source.
DESCRIPTION="the IPv6 /48 of a source has no limit"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/network: key\(Prefix::Network\),/network: None,/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
