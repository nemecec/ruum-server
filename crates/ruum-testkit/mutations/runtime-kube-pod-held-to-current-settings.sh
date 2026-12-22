# The Kubernetes driver holds a sandbox pod to the settings of the process that answers, not to the
# pod the seal names (card SANDBOX-2, RUNTIME-1). Security rule: the pod that gets launch data and
# tokens is exactly the one the driver sent, as only the seal can say it: with the current
# settings, a pod changed into what another release would send passes, and after each release the
# honest pods get no token.
DESCRIPTION="a sandbox pod is checked against the current settings, not against its seal"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/let want = match s\.sent_pod\.as_ref\(\) \{/let want = match None::<\&Value> {/'
TESTS="-p ruum-runtime --test kube a_sandbox_of_another_release_is_held_to_the_pod_it_was_made_as"
PLACEHOLDER=0
