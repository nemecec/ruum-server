# Card PRIV-2 (review T-5, PV-4; design 9.7): a choice covers only the records that the reporter saw.
DESCRIPTION="records that came after the preview are attached"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/Some\(seen\) => keep_seen\(records, &seen\.iter\(\)\.map\(String::as_str\)\.collect\(\)\)\?,/Some(_) => records,/'
TESTS="-p ruum-core --lib issues::tests::report_origin::a_record_after_the_preview_is_not_attached -- --exact"
PLACEHOLDER=0
