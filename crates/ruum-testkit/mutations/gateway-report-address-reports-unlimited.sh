# The reports of an anonymous visitor have no limit per client address (card REPORT-LIM,
# backlog T-233). Security rule: a fresh visit cookie gives no fresh report allowance.
DESCRIPTION="reports are not limited per client address"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/\(REPORT_ADDRESS, limits\.reports_per_address\)/(REPORT_ADDRESS, 1_000_000)/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
