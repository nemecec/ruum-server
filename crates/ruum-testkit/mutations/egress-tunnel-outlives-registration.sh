# The tunnels of a pod stay open after its registration ended or another pod took its address
# (card EGRESS-1).
DESCRIPTION="an open tunnel outlives its pod's registration"
FILE="crates/ruum-egress/src/policy.rs"
PERL='s/gone: e\.credential\.map\(\|_\| e\.life\.subscribe\(\)\)/gone: e.credential.and_then(|_| None)/'
TESTS="-p ruum-egress address_reuse"
PLACEHOLDER=0
