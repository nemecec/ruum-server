# The records of two people who sign in on one open page have one identifier (card CONSENT-1, Kimi
# review 1). Rule: a visit is a page in one app session.
DESCRIPTION="one visit covers two app sessions"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/ruum-visit-of-session\\0\{page\}\\0\{s\}/ruum-visit-of-session\\0{page}\\0{}/ && s/(ruum-visit-of-session\\0\{page\}\\0\{\})"\)/$1", s.len())/'
TESTS="-p ruum-gateway --lib"
PLACEHOLDER=0
