# A launch on the Kubernetes driver answers the token stored with the instance (card RT-TOKEN,
# backlog T-277, found on staging). Security rule: every run start gets a workload token made at
# its launch, so a run woken after the stored token expired is not refused by the runtime API,
# and no run starts with a token older than its own start.
DESCRIPTION="a launch answers the token stored with the instance"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/            if fresh\.is_none\(\) \{/            if false {/'
TESTS="-p ruum-runtime --test kube a_run_woken_long_after_the_start_gets_a_fresh_token"
PLACEHOLDER=0
