# A flood locks out the visitors that share its address and already use their apps (card
# GATEWAY-LOAD). Rule: a value that was valid a short time ago passes the limit of its source.
DESCRIPTION="a value that was valid does not pass the limit of its source"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/let known = self\.known\.get\(&lookup\.value\.hash\)\.is_some\(\);/let known = false;/'
TESTS="-p ruum-gateway --test gateway_load"
PLACEHOLDER=0
