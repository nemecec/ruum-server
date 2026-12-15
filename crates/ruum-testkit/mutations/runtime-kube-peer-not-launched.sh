# The Kubernetes driver's peer record answers for a pod that its instance record never launched
# (card RT-GATE; Kimi review of RT-GATE, finding 1). Security rule: only the pod whose uid the
# record's seal lists as launched is the sandbox at its address; a pod that a holder of the
# runtime token made with a sandbox's name and labels, or a run that never got its launch data,
# never admits a token.
DESCRIPTION="the Kubernetes driver's peer record admits a pod that was never launched"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/if !s\.launched\.iter\(\)\.any\(\|u\| u == pod_uid\) \{/if false {/'
TESTS="-p ruum-runtime --test kube"
PLACEHOLDER=0
