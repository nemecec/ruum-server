# A preview says when the visit can have more records than it shows (card APPREAD).
CARD="APPREAD"
DESCRIPTION="a preview does not say that records are missing"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/may_have_more: !complete,/may_have_more: complete \&\& false,/'
TESTS="-p ruum-core --lib issues::tests::report_origin::a_preview_says_when_it_does_not_show_all_records -- --exact"
PLACEHOLDER=0
