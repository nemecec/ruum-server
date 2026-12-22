# Card PRIV-2 (Kimi review, finding 10): the preview shows every value that Share as it is reveals.
DESCRIPTION="the preview shows only the first of two values of one name"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/if !of\.contains\(&text\)/if of.is_empty()/'
TESTS="-p ruum-core --lib issues::tests::report_origin::only_shown_values_are_revealed -- --exact"
PLACEHOLDER=0
