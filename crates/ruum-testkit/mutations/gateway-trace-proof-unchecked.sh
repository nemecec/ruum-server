# A page keeps a trace whose tag is wrong (card CONSENT-1). Security rule: a report never attaches
# the records of a trace that the page only names.
DESCRIPTION="a made-up proof of a trace is taken"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/constant_time_eq\(want\.as_bytes\(\), tag\.as_bytes\(\)\)/constant_time_eq(want.as_bytes(), want.as_bytes())/'
TESTS="-p ruum-gateway --test no_cookie"
PLACEHOLDER=0
