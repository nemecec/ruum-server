# The end of the container is read first, so a pod that the cluster removes is a crash of the app
# (card W-3p, W3C-F3).
DESCRIPTION="a drained or evicted pod reads as Completed"
FILE="crates/ruum-runtime/src/kube/pod.rs"
PERL='s/if removed_by_the_cluster\(pod\) && !ended_before_its_deletion\(pod, t\) \{/if false {/'
TESTS="-p ruum-runtime --lib kube::pod::tests::a_pod_that_the_cluster_removes_is_killed_with_any_code -- --exact"
PLACEHOLDER=0
