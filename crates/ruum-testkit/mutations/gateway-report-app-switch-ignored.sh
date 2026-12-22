# The handoff ignores the report switch of the app (card GATEWAY-3, finding GATEWAY-4). Security rule:
# strangers file nothing into the workspace of an app that takes no reports.
DESCRIPTION="an app with reports off still hands visits over to the report page"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/if !site\.info\.report_widget_enabled \{/if false {/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
