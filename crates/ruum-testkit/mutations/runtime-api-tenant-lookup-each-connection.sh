# Each new connection of an address starts a lookup of its own (card SMALL60, backlog T-444).
# Security rule: the connections of one tenant do not stop the new connections of another.
DESCRIPTION="the connections of one address do not share their lookup"
FILE="crates/ruum-runtime-api/src/caller.rs"
PERL='s/match known\.running\(\) \{/match known.running().filter(|_| false) {/'
TESTS="-p ruum-runtime-api --lib lookup_tests"
PLACEHOLDER=0
