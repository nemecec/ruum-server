# The bodies that the gateway reads for itself have no bound in all (card GW-2, review finding 1).
# Security rule: they stay below the connection cap and the memory limit.
DESCRIPTION="the open bodies in all are not bounded"
FILE="crates/ruum-gateway/src/own_bodies.rs"
PERL='s/global: share\.global,/global: usize::MAX,/'
TESTS="-p ruum-gateway --test own_bodies"
PLACEHOLDER=0
