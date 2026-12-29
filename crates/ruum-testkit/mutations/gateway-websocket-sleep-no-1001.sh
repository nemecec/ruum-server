# When an app sleeps or stops without sending a close frame, the gateway drops the WebSocket
# without sending 1001 (going away) (card LR-3).
DESCRIPTION="WebSockets get a bare cut instead of 1001 when the app ends"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/Ok\(0\) \| Err\(_\) => break Some\(CLOSE_IDLE\),/Ok(0) | Err(_) => break None,/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes"
PLACEHOLDER=0
