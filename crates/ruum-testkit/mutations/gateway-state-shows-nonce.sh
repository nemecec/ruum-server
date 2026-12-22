# The state of a sign-in holds the nonce itself (card GATEWAY-3, finding GATEWAY-2). Security rule: with
# the state, which the app origin can read, a code cannot be used in another browser.
DESCRIPTION="the state of a sign-in shows its nonce"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/URL_SAFE_NO_PAD\.encode\(credential_key\(&format!\("ruum-auth-nonce\\0\{nonce\}"\)\)\)/nonce.to_string()/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
