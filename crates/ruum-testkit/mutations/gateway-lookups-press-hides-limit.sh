# The press of "Report a problem" of a source over its limit goes on without its traces (card
# GATEWAY-LOAD, independent Kimi review, finding 4). Rule: the visitor hears of it and can press again.
DESCRIPTION="a limited press of the report button loses its traces silently"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/return pages::too_many_unknown_press\(site\.look\(\), retry_after\);/let _ = retry_after;/'
TESTS="-p ruum-gateway --test gateway_load"
PLACEHOLDER=0
