# The gateway passes a posted sign-in code on in an address (card GATEWAY-3, finding GATEWAY-2). Security
# rule: app code can read the addresses of its origin, so a usable code is never in one.
DESCRIPTION="the gateway puts a posted sign-in code into an address"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/let mut r = redirect\(CALLBACK_PATH\);/let mut r = redirect(\&format!("{CALLBACK_PATH}?code={code}\&state={state}"));/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
