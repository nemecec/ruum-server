# The address of the Kubernetes API in an app's manifest stays out of the container's environment
# (card SBX-3, review). Security rule: an app has no say in the test that its network policies hold.
DESCRIPTION="an app picks a path of the supervisor's test of the network policies"
FILE="crates/ruum-runtime/src/kube/pod.rs"
PERL='s/KUBELET_ENV\.contains\(&name\)/(KUBELET_ENV.contains(&name) \&\& name.is_empty())/'
TESTS="-p ruum-runtime --test kube the_launch_bounds_files_and_the_probe_gets_no_loader_settings"
PLACEHOLDER=0
