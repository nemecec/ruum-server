# The internal gateway passes the called app's ruum-* and ruum_* answer headers on to the calling
# app (card G-3c, backlog T-255). Rule: platform header names come only from the platform.
DESCRIPTION="internal gateway keeps ruum-* headers of the called app's answer"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/name\.starts_with\("ruum-"\)\n(\s*)\|\| name\.starts_with\("ruum_"\)\n(\s*)\|\| matches!\(name, "set-cookie"/false\n${1}|| false\n${2}|| matches!(name, "set-cookie"/'
TESTS="-p ruum-runtime-api --test t6_world calls::internal_gateway_answers_lose_cookies_and_platform_headers_and_record_each_call -- --exact"
PLACEHOLDER=0
