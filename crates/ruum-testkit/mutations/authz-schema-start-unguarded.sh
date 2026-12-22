# A server start writes its permission schema without the comparison with the recorded number.
# Security rule: an older release never replaces a newer permission schema (card OPS-9,
# RELIABILITY-5; design 12.7). This one removes the guard at its call in the server's wiring.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a server start writes its schema whatever a newer release recorded"
FILE="crates/ruum-server/src/wiring.rs"
PERL='s/let engine = SpiceDbAuthz::new\(cfg\)\.context\("set up the SpiceDB client"\)\?;/let engine = SpiceDbAuthz::connect(cfg).await?;/'
TESTS="-p ruum-server --bin ruum-server wiring::tests::a_start_keeps_the_permission_schema_of_a_newer_release -- --exact"
PLACEHOLDER=0
