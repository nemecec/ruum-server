# The proxy sends a visit's traces to the shared visit map for every app, also when the app's
# reports are off (review of REPORT-5, backlog T-325). Rule: only an app whose reports are on
# (the server switch and the app's report_widget.enabled) writes to the shared visit map.
DESCRIPTION="the proxy shares the traces of an app whose reports are off"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/            crate::telemetry::reports_on\(gw, site\),\n/            true,\n/'
TESTS="-p ruum-gateway --test report_visit_map"
PLACEHOLDER=0
