# An upload may take for ever (card GATEWAY-3, finding GATEWAY-5). Security rule: a byte now and then
# does not keep a place of the open requests.
DESCRIPTION="the body of a request to an app has no total time"
FILE="crates/ruum-gateway/src/uploads.rs"
PERL='s/\(since \+ limits\.idle\)\.min\(started \+ limits\.total\)/{ let _ = (started, limits.total); since + limits.idle }/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
