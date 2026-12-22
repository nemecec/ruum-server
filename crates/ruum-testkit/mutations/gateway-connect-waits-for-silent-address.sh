# The app gateway's own try to connect ends after a second (card SBX-2, finding S-6, its review).
# Security rule: the address of an ended sandbox is silent; a longer try would reach another
# tenant's sandbox that got the address meanwhile, with the request and its Ruum-User.
DESCRIPTION="the app gateway waits 5 s for a silent address"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/connect_timeout: crate::sandbox::PROBE_CONNECT,/connect_timeout: Duration::from_secs(5),/'
TESTS="-p ruum-gateway --lib the_proxy_does_not_wait_for_a_silent_address"
PLACEHOLDER=0
