# A request with a body that finds no instance counts as an error of the app although the platform
# took the instance away (card PUBLISH-2, RELIABILITY-6).
DESCRIPTION="the gateway does not ask the core who took the instance away"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/if !gw\.sandboxes\.taken_away\(&q, &url, deadline\)\.await \{/{/'
TESTS="-p ruum-gateway --test auto_rollback a_second_try_that_finds_no_instance_counts_only_when_the_app_is_at_fault -- --exact"
PLACEHOLDER=0
