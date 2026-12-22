# A build pod's program runs under a file size limit (card SBX-2, finding S-1). Security rule: an
# npm install script cannot fill the node's disk through /dev/termination-log.
DESCRIPTION="a build pod has no file size limit"
FILE="crates/ruum-runtime/src/builder/kube.rs"
PERL='s/ulimit -f \{blocks\} && exec node/: {blocks} && exec node/'
TESTS="-p ruum-runtime --test file_size a_build_cannot_grow_a_file_of_the_host_past_its_limit"
PLACEHOLDER=0
