# A connection from a pod's address pays the rate of the registered app before it shows
# the credential (backlog I6-17; Kimi review of EGRESS-1). Security rule: a pod with the address of
# an ended one takes nothing of the old app or its tenant.
DESCRIPTION="an address alone uses the rate of the app registered for it"
FILE="crates/ruum-egress/src/proxy.rs"
PERL='s/Err\(report\) = door\.take_connection_token/Err(report) = who.limit_state.take_connection_token/'
TESTS="-p ruum-egress unproven"
PLACEHOLDER=0
