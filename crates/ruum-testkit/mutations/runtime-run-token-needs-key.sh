# A token request without the run's token key gets a token (card RT-TOKEN, independent Kimi
# review finding 1). Security rule: only the sandbox supervisor, which holds the key in its own
# non-dumpable memory, gets a workload token from the supervisor listener, so the app can never
# fetch and print a token its supervisor did not redact first.
DESCRIPTION="a token request without the run's token key gets a token"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/        if !token_key_matches\(sealed_key, token_key\) \{/        if false {/'
TESTS="-p ruum-runtime --test kube a_token_request_without_the_supervisors_key_is_refused"
PLACEHOLDER=0
