# The report origin takes the report session cookie without the CSRF header (card G-4).
# Security rule: gateway.openapi.yaml "The report origin": the paths accept the cookie only
# together with Ruum-Report-Csrf, a token that only the report page holds.
DESCRIPTION="the report preview and filing skip the CSRF token"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/        \(Some\(v\), None\) => constant_time_eq\(v\.as_bytes\(\), s\.csrf\.as_bytes\(\)\),\n        _ => false,/        _ => true,/'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
