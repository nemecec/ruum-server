# The proof of a trace does not name the app session (card CONSENT-1). Security rule: the records
# of one session never join the page of another.
DESCRIPTION="a trace of another app session is taken"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/    h\.update\(&session\.unwrap_or_default\(\)\);\n//'
TESTS="-p ruum-gateway --lib"
PLACEHOLDER=0
