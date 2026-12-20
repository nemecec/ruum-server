# The handoffs of an anonymous visitor have no limit per client address (card REPORT-LIM,
# backlog T-233). Security rule: a fresh visit cookie (or none) gives no fresh allowance.
DESCRIPTION="report handoffs are not limited per client address"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/\(HANDOFF_ADDRESS, limits\.handoffs_per_address\)/(HANDOFF_ADDRESS, 1_000_000)/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
