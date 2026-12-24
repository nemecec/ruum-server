# A partner key that is not looked up because of a limit gets the 401 of a bad key (card
# GATEWAY-LOAD, backlog T-189). Rule: a partner never throws a good key away because of a flood.
DESCRIPTION="a limited partner key answers 401"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/(let value = Value::partner_key.*?\n.*?\n.*?\n\s*Err\(retry_after\) => return Outcome::)TooManyUnknown \{ retry_after \}/$1Unauthorized/'
TESTS="-p ruum-gateway --test gateway_load"
PLACEHOLDER=0
