# The Kubernetes driver puts the app's file size limit into the launch data (card SBX-2, finding
# S-1). Security rule: app code cannot fill the node's disk through /dev/termination-log.
DESCRIPTION="the launch data has no file size limit"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/file_size_limit: Some\(file_size_limit\(&rec\.limits\)\),/file_size_limit: None,/'
TESTS="-p ruum-runtime --test kube the_launch_bounds_files_and_the_probe_gets_no_loader_settings"
PLACEHOLDER=0
