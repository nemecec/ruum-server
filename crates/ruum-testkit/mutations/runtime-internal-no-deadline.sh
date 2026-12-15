# The internal gateway waits for a called app without a total deadline (card G-3c, backlog
# T-255). Rule: a call past its deadline is a clear 504 for the caller, and the called app's
# connection is closed.
DESCRIPTION="internal gateway has no total deadline of a call"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/tokio::time::timeout\(deadline, exchange\)/tokio::time::timeout(Duration::from_secs(3600), exchange)/'
TESTS="-p ruum-runtime-api --test t6_world calls::a_call_past_its_deadline_is_refused_and_its_connection_closed -- --exact"
PLACEHOLDER=0
