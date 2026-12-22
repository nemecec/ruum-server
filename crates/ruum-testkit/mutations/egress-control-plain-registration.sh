# The TLS control listener takes a registration without a credential or a lease (card EGRESS-1).
# Security rule: an address on Kubernetes is never enough to be an app, nor for ever.
DESCRIPTION="a pod is registered without a credential or a lease"
FILE="crates/ruum-egress/src/control.rs"
PERL='s/if s\.pods && \(reg/if !s.pods \&\& s.pods \&\& (reg/'
TESTS="-p ruum-egress --test control_tls"
PLACEHOLDER=0
