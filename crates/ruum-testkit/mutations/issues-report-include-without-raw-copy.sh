# A report keeps the choice include for a field that has no raw copy (card G-4).
# Security rule: design 9.7: include is possible only when the app keeps the raw copy, and only
# for the reporter's own values; otherwise the field is pseudonymised.
DESCRIPTION="include is kept without a raw copy"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/        if c == FieldChoice::Include && !\(raw_copy && with_raw\.contains\(&name\)\) \{/        if false \&\& c == FieldChoice::Include \&\& !(raw_copy \&\& with_raw.contains(\&name)) {/'
TESTS="-p ruum-core --lib issues::tests::report_origin"
PLACEHOLDER=0
