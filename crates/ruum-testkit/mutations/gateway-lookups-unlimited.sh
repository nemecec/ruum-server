# A source that sent too many unknown host names, cookies or keys is still looked up (card
# GATEWAY-LOAD, backlog G1A-3 and T-189). Security rule: such a flood stops before the database and
# the core are asked, so it takes them from nobody else.
DESCRIPTION="no source is ever over its limit of unknown values"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/\(over && !left\.is_zero\(\)\)\.then/(over \&\& false).then/'
TESTS="-p ruum-gateway --test gateway_load"
PLACEHOLDER=0
