# The supervisor sets the launch's file size limit (card SBX-2, finding S-1). Security rule: app
# code cannot fill the node's disk through /dev/termination-log, which the kubelet mounts writable
# without a size limit and does not count as the pod's storage.
DESCRIPTION="the sandbox supervisor sets no file size limit for the app"
FILE="crates/ruum-runtime/supervisor/src/run.rs"
PERL='s/if let Some\(n\) = launch\.file_size_limit$/if let Some(n) = launch.file_size_limit.filter(|_| false)/m'
TESTS="-p ruum-supervisor --test binary the_file_size_limit_holds_for_the_app"
PLACEHOLDER=0
