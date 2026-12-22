# The core checks every workload token with the published key set, its own key left out (card
# RT-SEC, backlog T-276). Rule: a core always accepts its own key, whatever the published set
# holds (a stale or late ConfigMap must not refuse the tokens it signs).
DESCRIPTION="the core refuses its own key when the published set lacks it"
FILE="crates/ruum-core/src/apps/workload_tokens.rs"
PERL='s/if kid\.is_some_and\(\|k\| k != self\.key\.kid\) \{/if kid.is_some() {/'
TESTS="-p ruum-core --lib cores_with_different_keys_accept_each_others_tokens_in_a_rotation"
PLACEHOLDER=0
