# Card PRIV-2: a preview never shows a server log text to a visitor.
DESCRIPTION="the preview shows the stored text of server records"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/let mut stored = if is_browser_log\(&r\.log\) \{/let mut stored = if true {/'
TESTS="-p ruum-core --lib issues::tests::report_origin::free_text_counts_as_personal -- --exact"
PLACEHOLDER=0
