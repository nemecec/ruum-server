# Every page that shows the proof of a trace keeps the trace (card CONSENT-1, Kimi review 1).
# Security rule: a proof copied from a cache gives nobody the records of another visitor.
DESCRIPTION="two pages keep one trace"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/            return owner\.visit == key && owner\.claim != Claim::Refused;/            return true;/'
TESTS="-p ruum-gateway --test no_cookie"
PLACEHOLDER=0
