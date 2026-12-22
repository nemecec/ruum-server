# A request from a pod's address passes without the pod's credential (backlog I6-17). Security
# rule: a new pod with the address of an ended one never runs as the old app.
DESCRIPTION="the egress proxy takes a pod's address without its credential"
FILE="crates/ruum-egress/src/proxy.rs"
PERL='s/\|want\| proxy_credential_ok\(&head_text, want\)/|want| proxy_credential_ok(\&head_text, want) || !want.is_empty()/'
TESTS="-p ruum-egress address_reuse"
PLACEHOLDER=0
