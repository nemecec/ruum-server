# One client may open any number of telemetry and report bodies (card GW-2, review finding 1). Security
# rule: one client cannot take the connections of every tenant.
DESCRIPTION="the open bodies of an address are not bounded"
FILE="crates/ruum-gateway/src/own_bodies.rs"
PERL='s/per_key: share\.per_address,/per_key: usize::MAX,/'
TESTS="-p ruum-gateway --test own_bodies"
PLACEHOLDER=0
