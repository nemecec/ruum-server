# The gateway sends a state that the platform refuses (backlog S-52). Rule: a long return address
# never breaks a sign-in on an app origin.
DESCRIPTION="the gateway sends a sign-in state of any length"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/if sealed\.len\(\) > STATE_MAX \{/if false {/'
TESTS="-p ruum-gateway --test app_origin a_long_return_address"
PLACEHOLDER=0
