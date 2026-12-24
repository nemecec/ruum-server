# A GET that was sent once more already gets another new try at the next address of a sandbox (cards
# GATEWAY-LOAD, backlog T-101, and PUBLISH-2). Rule: an app gets a request twice at most.
DESCRIPTION="a new try at each address"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/!out\.sent_again && may_retry_closed/may_retry_closed/'
TESTS="-p ruum-gateway --test auto_rollback a_request_that_was_sent_again_gets_no_further_try_at_another_address -- --exact"
PLACEHOLDER=0
