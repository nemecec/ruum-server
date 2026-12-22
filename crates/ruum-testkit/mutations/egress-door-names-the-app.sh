# A refusal at the door of a pod's address is logged and counted for the registered app (backlog
# I6-17; Kimi review of EGRESS-1).
DESCRIPTION="a refusal before the credential is charged to the app registered for the address"
FILE="crates/ruum-egress/src/proxy.rs"
PERL='s/(door\.take_connection_token\(&who\.limits\) \{\s+return Admission::OverRate \{\s+who: )None/$1Some(who.clone())/'
TESTS="-p ruum-egress unproven"
PLACEHOLDER=0
