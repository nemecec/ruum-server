# Signed-in visitors of a public app skip the app's and the tenant's report limits, and a new
# app session gives a new allowance (card G-4, Kimi review round 2, finding 1). Security rule:
# design 9.7 "Public apps limit reports per visitor and per app".
DESCRIPTION="signed-in visitors of a public app skip the report limits"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/    if !v\.public \{\n        return Vec::new\(\);/    if !v.public || v.session.is_some() {\n        return Vec::new();/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
