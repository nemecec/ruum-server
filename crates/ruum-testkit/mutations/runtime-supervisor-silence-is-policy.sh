# The supervisor takes silence for a network policy only while the allowed path connects (card
# SBX-3). Security rule: a pod whose network does not work yet does not start its app.
DESCRIPTION="a silent network alone starts an app"
FILE="crates/ruum-runtime/supervisor/src/policies.rs"
PERL='s/if let Err\(e\) = (TcpStream::connect_timeout\(&allowed, left\.min\(ALLOWED_WITHIN\)\))/if let (Err(e), false) = ($1, true)/'
TESTS="-p ruum-supervisor --test policies a_silent_network_stops_the_start"
PLACEHOLDER=0
