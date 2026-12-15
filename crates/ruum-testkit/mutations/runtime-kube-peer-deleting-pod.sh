# The Kubernetes driver's peer record answers for a pod that is being deleted or not running
# (card RT-GATE, backlog T-252). Security rule: a stopped or replaced sandbox's address never
# admits its tokens; a pod has its deletion time from the moment of the delete, before its
# address can be given to another pod.
DESCRIPTION="the Kubernetes driver's peer record admits a pod that is being deleted or not running"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/Some\(s\) if !deleting && phase == Some\("Running"\) => found\.push\(\(s, p\)\),/Some(s) => found.push((s, p)),/'
TESTS="-p ruum-runtime --lib"
PLACEHOLDER=0
