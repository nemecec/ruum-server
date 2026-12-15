# The internal gateway passes the called app's Set-Cookie on to the calling app (card G-3c,
# backlog T-255). Rule: the caller is another app, never a browser; cookies of the called app
# never reach it.
DESCRIPTION="internal gateway keeps Set-Cookie of the called app's answer"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/matches!\(name, "set-cookie" \| "set-cookie2" \| "content-length"\)/matches!(name, "content-length")/'
TESTS="-p ruum-runtime-api --test t6_world calls::internal_gateway_answers_lose_cookies_and_platform_headers_and_record_each_call -- --exact"
PLACEHOLDER=0
