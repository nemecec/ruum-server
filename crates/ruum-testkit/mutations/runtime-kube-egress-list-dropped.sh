# An app with egress.allow reaches every host (card EGRESS-1). Security rule: an app gets only what
# its app.yaml declares.
DESCRIPTION="the driver registers an app without its allow list"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/allow: rec\.egress_allow\.clone\(\)/allow: rec.egress_allow.clone().filter(|_| false)/'
TESTS="-p ruum-runtime --test kube every_run_has_its_own_egress_credential"
PLACEHOLDER=0
