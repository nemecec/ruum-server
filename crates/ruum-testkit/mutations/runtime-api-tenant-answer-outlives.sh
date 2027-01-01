# A failed lookup prolongs the old answer (card SMALL60, backlog T-444).
# Security rule: an address that another tenant has now is not counted for the old one.
DESCRIPTION="an old tenant answer stays when the lookup after it fails"
FILE="crates/ruum-runtime-api/src/caller.rs"
PERL='s/known\.answer = Some\(\(None, Instant::now\(\) \+ FAILED_TTL\)\);\s+None/known.answer = Some((known.share, Instant::now() + FAILED_TTL)); known.share/s'
TESTS="-p ruum-runtime-api --lib lookup_tests"
PLACEHOLDER=0
