# A cookie with a byte that is not ASCII hides every other cookie (card GATEWAY-3, finding GATEWAY-3).
# Security rule: an app cannot lock a visitor out of the sign-in with a cookie.
DESCRIPTION="one cookie that is not ASCII hides the session"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/\.flat_map\(\|v\| v\.as_bytes\(\)\.split/.filter(|v| v.to_str().is_ok()).flat_map(|v| v.as_bytes().split/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
