# After an app sends its own WebSocket close frame, the gateway writes a second close frame
# (card LR-3).
DESCRIPTION="the gateway writes a second close frame after the app already sent one"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/&& !frames\.saw_close\(\)/&& { let _ = frames.saw_close(); true }/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes"
PLACEHOLDER=0
