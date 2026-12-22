# The time of a body starts again with each byte (card GW-2, review finding 1). Security rule: the time
# of a body that the gateway reads for itself is a total.
DESCRIPTION="a byte now and then keeps a body open for ever"
FILE="crates/ruum-gateway/src/own_bodies.rs"
PERL='s/match tokio::time::timeout_at\(until,/match tokio::time::timeout_at(until.max(Instant::now() + Duration::from_secs(1)),/'
TESTS="-p ruum-gateway --test own_bodies"
PLACEHOLDER=0
