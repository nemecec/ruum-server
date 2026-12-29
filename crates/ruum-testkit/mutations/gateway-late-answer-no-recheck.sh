# An answer that begins long after the check goes out before anybody asks again (card LR-3). Security
# rule: a removed right ends what is open within 5 s, also a long poll that the app still holds.
DESCRIPTION="a late answer is not rechecked before its head"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/if first <= tokio::time::Instant::now\(\) \{/if false \&\& first <= tokio::time::Instant::now() {/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes"
PLACEHOLDER=0
