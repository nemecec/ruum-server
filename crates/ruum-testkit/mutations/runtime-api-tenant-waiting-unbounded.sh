# The connections of one tenant that wait for a lookup have no bound (card SMALL60).
# Security rule: the connections of one tenant do not stop the new connections of another.
DESCRIPTION="any number of one tenant's connections wait for a lookup"
FILE="crates/ruum-runtime-api/src/caller.rs"
PERL='s/s\.waiting < max;/s.waiting < max * 100;/'
TESTS="-p ruum-runtime-api --lib lookup_tests"
PLACEHOLDER=0
