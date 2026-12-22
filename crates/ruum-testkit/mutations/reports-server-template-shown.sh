# Card PRIV-2 (Kimi review, finding 9): a preview never shows the message template of a server record to a visitor.
DESCRIPTION="the preview shows the template of server records"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/template: r\.log\.template\.clone\(\)\.filter\(\|_\| own\),/template: r.log.template.clone(),/'
TESTS="-p ruum-core --lib issues::tests::report_origin::free_text_counts_as_personal -- --exact"
PLACEHOLDER=0
