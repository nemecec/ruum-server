# Card PRIV-2 (Kimi review, finding 12; design 9.7): a report that does not say which records the reporter saw reveals no value.
DESCRIPTION="a report without record IDs reveals values"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/None => records\.into_iter\(\)\.map\(without_raw\)\.collect\(\),/None => records,/'
TESTS="-p ruum-core --lib issues::tests::report_origin::only_shown_values_are_revealed -- --exact"
PLACEHOLDER=0
