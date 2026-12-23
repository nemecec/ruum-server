# A failed launch has two clean-ups since EGRESS-1 (its egress registration, its claim). A claim must
# count as in work until both have ended, else a retry of the pod is refused for ever.
DESCRIPTION="a claim counts as in work only until the first clean-up of a failed launch"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/\+ 2 \* LAUNCH_RELEASE_WITHIN\.as_secs\(\)/+ LAUNCH_RELEASE_WITHIN.as_secs()/'
TESTS="-p ruum-runtime --test kube a_retry_while_a_claim_is_given_back"
PLACEHOLDER=0
