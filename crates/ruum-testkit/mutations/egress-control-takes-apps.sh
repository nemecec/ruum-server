# The control listener talks to a registered app (card EGRESS-1).
DESCRIPTION="a registered app reaches the egress control port"
FILE="crates/ruum-egress/src/tls.rs"
PERL='s/if policy\.identify\(canonical\(peer\.ip\(\)\)\)\.is_some\(\)/if policy.identify(canonical(peer.ip())).is_some() \&\& peer.port() == 0/'
TESTS="-p ruum-egress --test control_tls"
PLACEHOLDER=0
