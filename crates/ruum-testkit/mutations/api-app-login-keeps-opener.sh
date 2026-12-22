# The platform redirect with the sign-in code keeps the page that opened it (card GATEWAY-3, finding
# GATEWAY-2). Security rule: app code cannot read the code also when the gateway never sees the callback.
DESCRIPTION="the redirect with the sign-in code has no Cross-Origin-Opener-Policy"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/HeaderValue::from_static\("same-origin"\)/HeaderValue::from_static("unsafe-none")/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
