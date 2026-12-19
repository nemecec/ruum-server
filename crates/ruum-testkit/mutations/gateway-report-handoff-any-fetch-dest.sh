# The report handoff gives a code to a navigation of a frame, not only of a window (card
# GW-SHARED, backlog T-235). Security rule: gateway.openapi.yaml /.ruum/v1/reports/handoff,
# decision 0006-15: neither a script nor a frame of the app can collect a code
# (Sec-Fetch-Dest document only).
DESCRIPTION="the report handoff answers a navigation of a frame"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/    if only\("sec-fetch-dest"\) != \["document"\] \{/    if false \&\& only("sec-fetch-dest") != ["document"] {/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
