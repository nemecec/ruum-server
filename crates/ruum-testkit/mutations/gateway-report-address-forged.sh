# The gateway takes X-Forwarded-For from any peer, so a client picks its own address per
# request (card REPORT-LIM, backlog T-233). Security rule: only a local proxy's header counts.
DESCRIPTION="the report client address trusts a client's X-Forwarded-For"
FILE="crates/ruum-gateway/src/reports/address.rs"
PERL='s/    if !is_proxy\(peer\) \{\n        return Some\(\(peer\.to_canonical\(\), Source::Peer\)\);/    if false \&\& !is_proxy(peer) {\n        return Some((peer.to_canonical(), Source::Peer));/'
TESTS="-p ruum-gateway --lib"
PLACEHOLDER=0
