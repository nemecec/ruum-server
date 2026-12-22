# The callback does not cut off the page that opened it (card GATEWAY-3, finding GATEWAY-2). Security
# rule: app code cannot read the address of a callback in a window that it opened.
DESCRIPTION="the sign-in callback has no Cross-Origin-Opener-Policy"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/HeaderValue::from_static\("same-origin"\)/HeaderValue::from_static("unsafe-none")/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
