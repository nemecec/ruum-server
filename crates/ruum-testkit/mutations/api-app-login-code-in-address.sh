# The platform sends the sign-in code in the address of the callback (card GATEWAY-3, finding GATEWAY-2).
# Security rule: app code can read the addresses of its origin, so a usable code is never in one.
DESCRIPTION="the sign-in code goes to the app origin in an address"
FILE="crates/ruum-api/src/routes/auth.rs"
PERL='s/<form method=\\"post\\"/<form method=\\"get\\"/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
