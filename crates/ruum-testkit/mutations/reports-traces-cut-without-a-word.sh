# A preview says when the visit can have more traces than it read (card APPREAD).
CARD="APPREAD"
DESCRIPTION="a preview does not say that traces of the visit are missing"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/complete: complete && v\.traces\.len\(\) < MAX_TRACES,/complete,/'
TESTS="-p ruum-core --lib issues::tests::report_origin::a_preview_says_when_the_visit_can_have_more_traces -- --exact"
PLACEHOLDER=0
