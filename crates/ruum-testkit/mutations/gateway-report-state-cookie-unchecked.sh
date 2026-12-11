# createReportSession redeems a handoff code without the report page's state cookie (card G-4).
# Security rule: gateway.openapi.yaml createReportSession: only with the state cookie that the
# report page set before the handoff (a code that leaks through a referrer or a log is useless).
DESCRIPTION="createReportSession ignores the state cookie"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/        \|\| !cookie_ok\n/        || (false && !cookie_ok)\n/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
