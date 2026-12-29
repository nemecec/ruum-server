# After a publish, open WebSockets get 1008 (policy violation) instead of 1012 (service restart)
# (card LR-3).
DESCRIPTION="WebSockets close with 1008 instead of 1012 after a publish"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/break \(Some\(CLOSE_RESTART\), false\);/break (Some(CLOSE_POLICY), false);/g'
TESTS="-p ruum-gateway --test long_answers_and_close_codes"
PLACEHOLDER=0
