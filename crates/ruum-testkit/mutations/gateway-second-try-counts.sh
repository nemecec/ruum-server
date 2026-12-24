# The second try of a request that finds no instance counts as an error of the app without a question to
# the core (card PUBLISH-2, RELIABILITY-6).
DESCRIPTION="a failed second try always counts"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/if !gw\.sandboxes\.taken_away\(&q, &url, deadline\)\.await \{/if !again || !gw.sandboxes.taken_away(&q, &url, deadline).await {/'
TESTS="-p ruum-gateway --test auto_rollback a_second_try_that_finds_no_instance_counts_only_when_the_app_is_at_fault -- --exact"
PLACEHOLDER=0
