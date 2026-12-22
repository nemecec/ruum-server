# The open requests of one tenant have no share (card GW-2, T-5 finding S-3). Security rule: one
# tenant cannot take the open places of the gateway from the other tenants.
DESCRIPTION="the open requests of a tenant are not bounded"
FILE="crates/ruum-gateway/src/sandbox.rs"
PERL='s/per_tenant: self\.config\.open_per_tenant,/per_tenant: usize::MAX,/'
TESTS="-p ruum-gateway --test open_requests"
PLACEHOLDER=0
