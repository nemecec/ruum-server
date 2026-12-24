# The proxy sends a request again though the app began to answer it (card GATEWAY-LOAD, backlog
# T-101). Rule: a second try only when no byte of an answer came.
DESCRIPTION="a retry also after a part of an answer"
FILE="crates/ruum-gateway/src/connections.rs"
PERL='s/self\.kept\.load\(Ordering::SeqCst\) && !self\.answered\.load\(Ordering::SeqCst\)/self.kept.load(Ordering::SeqCst)/'
TESTS="-p ruum-gateway --lib --test gateway_load"
PLACEHOLDER=0
