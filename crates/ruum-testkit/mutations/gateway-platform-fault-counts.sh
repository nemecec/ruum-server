# A stop by the platform counts as a server error of the app (card PUBLISH-2, RELIABILITY-6): a
# node drain rolls back a good release.
DESCRIPTION="the gateway ignores platform_fault"
FILE="crates/ruum-gateway/src/sandbox.rs"
PERL='s/let fault = answer\.platform_fault;/let fault = false;/'
TESTS="-p ruum-gateway --test auto_rollback a_platform_fault_never_counts_towards_a_rollback -- --exact"
PLACEHOLDER=0
