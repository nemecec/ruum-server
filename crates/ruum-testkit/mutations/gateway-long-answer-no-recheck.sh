# A long HTTP answer is never checked again (card LR-3, finding F-2). Security rule: a removed role or
# right ends an open answer within 5 s, as an open WebSocket.
DESCRIPTION="a long HTTP answer is not rechecked"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/Some\(watch\) => recheck::guarded\(answer, watch\),/Some(_) => answer,/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes"
PLACEHOLDER=0
