# An app sign-in has 10 minutes again (backlog A-32). Rule: a first sign-in, with an account and a code
# by email, fits into the time of the gateway's state, as it fits into the platform's.
DESCRIPTION="the gateway's sign-in state lives 10 minutes"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/STATE_SECONDS: i64 = 1200/STATE_SECONDS: i64 = 600/'
TESTS="-p ruum-gateway --test app_origin an_app_sign_in_has_twenty_minutes"
PLACEHOLDER=0
