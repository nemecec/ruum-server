# An EGRESS_DENY entry that does not parse is dropped silently (backlog S-38): the proxy starts
# without the host or platform address the operator meant to deny.
DESCRIPTION="the egress proxy drops a bad EGRESS_DENY entry silently"
FILE="crates/ruum-egress/src/addr.rs"
PERL='s/Err\(_\) => return Err\(bad\(\)\),/Err(_) => { let _ = bad; }/'
TESTS="-p ruum-egress"
PLACEHOLDER=0
