# A long HTTP answer is never checked again (card LR-3, finding F-2). Security rule: a removed
# role or right ends an open stream within 5 s, just as for an open WebSocket.
DESCRIPTION="a long HTTP answer is not rechecked"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/let answer = rechecked\(/let _ = (\&gw, \&site, \&out.headers, \&from.visitor, started); let answer = if true { answer } else { rechecked(/; s/        started,\n    \);/        started,\n    ) };/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes"
PLACEHOLDER=0
