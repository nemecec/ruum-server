# An internal gateway call passes although its hop could not be written to the audit log (card
# G-3c; design 9.10: every hop is in the audit log). Rule: no record, no call.
DESCRIPTION="internal gateway call passes without its audit record"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/(Some\(claims\.jti\),\n\s*\)\n\s*\.await)\?;/${1}.ok();/'
TESTS="-p ruum-runtime-api --test t6_world calls::a_hop_that_cannot_be_recorded_does_not_happen -- --exact"
PLACEHOLDER=0
