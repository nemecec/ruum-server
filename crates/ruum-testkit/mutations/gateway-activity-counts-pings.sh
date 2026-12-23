# The heartbeats of a WebSocket count as data (card LR-2): a forgotten browser tab keeps its app awake.
DESCRIPTION="WebSocket pings keep an app awake"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/self\.data = matches!\(self\.head\[0\] & 0x0f, 0\.\.=2\);/self.data = true;/'
TESTS="-p ruum-gateway --test open_activity"
PLACEHOLDER=0
