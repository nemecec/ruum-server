# The lookups of one tenant may take every place (card SMALL60, backlog T-444).
# Security rule: the connections of one tenant do not stop the new connections of another.
DESCRIPTION="the lookups of one tenant take the places of all"
FILE="crates/ruum-runtime-api/src/caller.rs"
PERL='s/LOOKUPS_PER_TENANT: usize = 2/LOOKUPS_PER_TENANT: usize = 800/'
TESTS="-p ruum-runtime-api --lib lookup_tests"
PLACEHOLDER=0
