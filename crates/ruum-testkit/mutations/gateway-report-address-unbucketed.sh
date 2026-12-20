# An anonymous visitor of a public app counts in no bucket of its client address, so a fresh
# visit cookie on each request gives a fresh allowance (card REPORT-LIM, backlog T-233). Security
# rule: one client cannot use up a tenant's public report budget by minting cookies.
DESCRIPTION="anonymous report visitors are not counted by address"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/    if v\.session\.is_some\(\) \{\n        return Some\(Vec::new\(\)\);/    if v.session.is_some() || true {\n        return Some(Vec::new());/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
