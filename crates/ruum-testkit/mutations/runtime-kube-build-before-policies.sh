# The build pod's program waits until the network policies hold for its pod (card SBX-2, N-1, Kimi
# round 4). Security rule: no install script or build command runs while the node's policy agent
# does not know the pod yet and lets it reach the nodes, the API and the metadata address.
DESCRIPTION="a build starts before the network policies hold for its pod"
FILE="crates/ruum-runtime/src/builder/kube.rs"
PERL='s/^  await policies\(\);\n//m'
TESTS="-p ruum-runtime --test build_policies"
PLACEHOLDER=0
