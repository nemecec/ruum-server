# Debug of a report row prints the reporter's e-mail address (backlog T-200, card G-4).
# Security rule: personal data never reaches logs through Debug (tracing's ?value, assertion
# messages).
DESCRIPTION="Debug of FullReportRow prints the e-mail"
FILE="crates/ruum-core/src/issues/store.rs"
PERL='s/(debug_struct\("FullReportRow"\)[^;]*?\n)                &format_args!\("\{\}", redacted_email\(&self\.reporter_email\)\),/${1}                &self.reporter_email,/'
TESTS="-p ruum-core --lib issues::tests::debug_of_report_types_never_prints_an_address_or_a_value -- --exact"
PLACEHOLDER=0
