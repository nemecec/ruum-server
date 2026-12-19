# A report that the core refused keeps its session claimed, so the reporter cannot correct
# and send it again (card GW-SHARED; Kimi review of GW-SHARED, finding 1). Rule:
# gateway.openapi.yaml createAppReport: a refused report (422) is not filed and its session
# stays usable.
DESCRIPTION="the claim of a refused report's session is never released"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/            e\.value\.2 = false;\n//'
TESTS="-p ruum-gateway --test report_origin"
PLACEHOLDER=0
