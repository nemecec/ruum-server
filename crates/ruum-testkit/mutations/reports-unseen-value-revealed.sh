# Card PRIV-2 (review T-5, PV-4): a value that the preview did not show is not covered by the choice of its field.
DESCRIPTION="a record keeps a raw copy that the preview did not show"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/out\.push\(without_raw\(r\)\);/out.push(r);/'
TESTS="-p ruum-core --lib issues::tests::report_origin::a_value_that_the_preview_did_not_show_is_not_revealed -- --exact"
PLACEHOLDER=0
