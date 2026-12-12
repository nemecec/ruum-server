# A report takes the traces of another session of the same browser visit (card G-4, review
# finding 5). Security rule: design 9.7 "only records of this visitor"; an anonymous report never
# takes the traces that a signed-in session of the same browser started, and the other way round.
DESCRIPTION="a report takes the traces of every session of the visit"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/\.filter\(\|t\| t\.site == site && t\.session == session_hash\)/.filter(|t| t.site == site)/'
TESTS="-p ruum-gateway --lib reports::tests"
PLACEHOLDER=0
