# One try to connect to a called app ends after a second (card SBX-2, finding S-6, its review).
# Security rule: the address of an ended sandbox is silent; a longer try would reach another
# tenant's sandbox that got the address meanwhile, with the request's body and its Ruum-User.
DESCRIPTION="the internal gateway waits 5 s for a silent address"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/\.connect_timeout\(ADDRESS_CONNECT\)/.connect_timeout(Duration::from_secs(5))/'
TESTS="-p ruum-runtime-api --test t6_world a_held_call_does_not_wait_for_a_silent_address_that_moved"
PLACEHOLDER=0
