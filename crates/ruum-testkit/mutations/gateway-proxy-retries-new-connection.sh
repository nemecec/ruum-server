# The proxy sends a request again though its connection was new (card GATEWAY-LOAD, backlog T-101).
# Rule: a second try only for a kept connection that the app closed in the meantime.
DESCRIPTION="a retry also after a new connection closed"
FILE="crates/ruum-gateway/src/connections.rs"
PERL='s/self\.kept\.load\(Ordering::SeqCst\) && !self/!self/'
TESTS="-p ruum-gateway --lib --test gateway_load"
PLACEHOLDER=0
