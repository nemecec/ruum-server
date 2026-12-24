# The gateway takes code paths such as Self::default for IPv6 addresses (card TELE-KEEP, T-176).
# Rule: a code path in a browser error stays readable.
DESCRIPTION="the gateway redacts code paths as addresses"
FILE="crates/ruum-gateway/src/telemetry.rs"
PERL='s/looks_like_ipv6\(cand, prev, next\) && holds_address\(run\)/looks_like_ipv6(cand, prev, next) \&\& (holds_address(run) || true)/'
TESTS="-p ruum-gateway --lib telemetry::tests::text_drops_long_values_bare_queries_any_cookie_header_and_touched_ipv6 -- --exact"
PLACEHOLDER=0
