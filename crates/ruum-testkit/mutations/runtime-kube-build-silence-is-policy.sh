# The build pod's program takes a silent Kubernetes API for the pod's network policy only when the
# pod's node is silent too (card SBX-2, N-1, Kimi round 5). Security rule: a busy API server does
# not start an install script before the node's policy agent knows the pod.
DESCRIPTION="a silent Kubernetes API alone starts a build"
FILE="crates/ruum-runtime/src/builder/kube.rs"
PERL='s/refused\.every\(\(r\) => r === .silent.\)/refused[0] === "silent"/'
TESTS="-p ruum-runtime --test build_policies a_silent_api_alone_does_not_start_a_build"
PLACEHOLDER=0
