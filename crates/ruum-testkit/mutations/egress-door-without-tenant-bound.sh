# The silent connections from the addresses of one tenant's pods have no bound together, so they can
# fill the proxy (backlog S-55).
DESCRIPTION="connections without a credential have no bound per tenant"
FILE="crates/ruum-egress/src/limits.rs"
PERL='s/if !tenant\.try_wait\(\)/if !tenant.try_wait() \&\& false/'
TESTS="-p ruum-egress --lib unproven"
PLACEHOLDER=0
