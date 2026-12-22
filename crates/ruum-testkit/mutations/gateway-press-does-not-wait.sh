# The press of the report button answers before its traces are in the shared map (card CONSENT-1,
# Kimi review 2). Rule: a report on another replica never misses the records of its page.
DESCRIPTION="a report can start before its records are shared"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/gw\.shared_visits\.written\(\)\.await;/();/'
TESTS="-p ruum-gateway --test report_visit_map"
PLACEHOLDER=0
