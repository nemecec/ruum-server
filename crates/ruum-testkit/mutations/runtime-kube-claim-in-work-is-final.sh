# A launch request that finds a claim which is still in work is refused for ever (card SANDBOX-2,
# independent Kimi review finding 3). Rule: a claim that is given back can be taken again by the
# same pod, so a slow database does not end a new sandbox.
DESCRIPTION="a retry during a claim release is refused for ever"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/Ok\(Some\(age\)\) if age >= LAUNCH_CLAIM_IN_WORK/Ok(Some(_))/'
TESTS="-p ruum-runtime --test kube a_retry_while_a_claim_is_given_back_is_told_to_ask_again"
PLACEHOLDER=0
