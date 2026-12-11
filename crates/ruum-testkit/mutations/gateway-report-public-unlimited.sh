# Anonymous reports of a public app have no limit per app (card G-4).
# Security rule: design 9.7 "Public apps limit reports per visitor and per app, to stop spam".
DESCRIPTION="reports of a public app are not limited per app"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/( +)limits\.reports_per_app,/$1u32::MAX,/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
