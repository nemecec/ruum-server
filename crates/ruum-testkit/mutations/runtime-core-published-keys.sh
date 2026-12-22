# The core checks a workload token of another kid with its own key only (card RT-SEC, backlog
# T-276). Rule: during a key rotation each core accepts the published keys, so a new key is
# accepted before it signs and tokens of the old key pass until they expire.
DESCRIPTION="the core ignores the published workload key set"
FILE="crates/ruum-core/src/apps/workload_tokens.rs"
PERL='s/if kid\.is_some_and\(\|k\| k != self\.key\.kid\) \{/if false {/'
TESTS="-p ruum-core --lib cores_with_different_keys_accept_each_others_tokens_in_a_rotation"
PLACEHOLDER=0
