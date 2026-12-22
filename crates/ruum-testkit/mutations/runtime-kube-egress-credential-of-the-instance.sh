# Every pod has the same credential at the egress proxy (backlog I6-17). Security rule: a pod's
# credential is its own, so an address alone or with another pod's credential opens nothing.
DESCRIPTION="a new run has the egress credential of the run before"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/let label = format!\(\"ruum-egress-credential-v1\\0\{pod\}\\0\{pod_uid\}\"\);/let label = format!(\"ruum-egress-credential-v1\\0{}\\0{}\", pod.len(), pod_uid.len());/'
TESTS="-p ruum-runtime --test kube every_run_has_its_own_egress_credential"
PLACEHOLDER=0
