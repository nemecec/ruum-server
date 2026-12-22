# The telemetry bodies of one tenant have no share (card GW-2, review finding 1). Security rule: the
# visitors of one tenant's apps cannot stop the telemetry of the others.
DESCRIPTION="the open telemetry bodies of a tenant are not bounded"
FILE="crates/ruum-gateway/src/own_bodies.rs"
PERL='s/per_tenant: share\.per_tenant,/per_tenant: usize::MAX,/'
TESTS="-p ruum-gateway --test own_bodies"
PLACEHOLDER=0
