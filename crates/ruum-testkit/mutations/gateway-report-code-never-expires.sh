# A handoff code works after its life (60 s) ended (card G-4).
# Security rule: gateway.openapi.yaml createReportSession: the code is used once, within 60 s.
DESCRIPTION="createReportSession accepts an expired code"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/Ok\(e\.filter\(\|e\| Instant::now\(\) < e\.expires\)/Ok(e.filter(|_| true)/'
TESTS="-p ruum-gateway --test t6_world"
PLACEHOLDER=0
