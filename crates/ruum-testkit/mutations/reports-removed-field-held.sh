# Card PRIV-2 (review T-5, PV-4; design 9.7): a removed field never makes its encrypted original live longer.
DESCRIPTION="the raw copy of a removed field is held"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/Some\(FieldChoice::Include \| FieldChoice::Pseudonymise\)\n/Some(_)\n/'
TESTS="-p ruum-core --lib issues::tests::report_origin::a_removed_field_is_not_held -- --exact"
PLACEHOLDER=0
