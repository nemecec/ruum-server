# The shutdown does not wait for writes without a client (card IDEMP-1, WEB-4). Rule: a deploy does not
# cut a write whose client went away while there is grace time.
DESCRIPTION="the wait for keyed writes ends at once"
FILE="crates/ruum-api/src/auth.rs"
PERL='s/wait_for\(\|n\| \*n == 0\)/wait_for(|_| true)/'
TESTS="-p ruum-api --lib auth::tests::the_shutdown_waits_for_a_write_without_its_client"
PLACEHOLDER=0
