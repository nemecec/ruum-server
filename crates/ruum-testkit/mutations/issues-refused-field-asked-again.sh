# A refused field can be asked again in a new reveal request.
# Security rule: once a reporter refuses a field, nobody can ask again about it (`409 conflict`,
# design 9.7 "Asking again later", card X-2).
DESCRIPTION="createIssueRevealRequest lets a caller ask again about a refused field"
FILE="crates/ruum-core/src/issues/reveal.rs"
PERL='s/        if report\.refused_fields\.iter\(\)\.any\(\|r\| r == f\) \{/        if false \&\& report.refused_fields.iter().any(|r| r == f) {/'
TESTS="-p ruum-core --lib issues::tests::a_refused_field_cannot_be_asked_again_and_allow_after_all_works -- --exact"
PLACEHOLDER=0
