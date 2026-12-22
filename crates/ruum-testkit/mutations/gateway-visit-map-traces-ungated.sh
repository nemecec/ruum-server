# The traces that a page proved go to the shared visit map for every app, also when the app's
# reports are off (review of REPORT-5, backlog T-325; card CONSENT-1). Rule: only an app whose
# reports are on writes to the shared visit map.
DESCRIPTION="a page shares the traces of an app whose reports are off"
FILE="crates/ruum-gateway/src/telemetry.rs"
PERL='s/let share = reports_on\(gw, site\);/let share = true;/'
TESTS="-p ruum-gateway --test report_visit_map"
PLACEHOLDER=0
