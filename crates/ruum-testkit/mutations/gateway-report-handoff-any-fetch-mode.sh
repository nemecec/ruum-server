# The report handoff gives a code to any request, not only a top-level navigation (card G-4).
# Security rule: gateway.openapi.yaml /.ruum/v1/reports/handoff, decision 0006-15: a script of the
# app cannot collect a code (Sec-Fetch-Mode navigate only).
DESCRIPTION="the report handoff answers a fetch of an app script"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/    if only\("sec-fetch-mode"\) != \["navigate"\] \{/    if false \&\& only("sec-fetch-mode") != ["navigate"] {/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
