# The core ignores the report switch of the app (card GATEWAY-3, finding GATEWAY-4). Security rule: a
# report session from before the switch went off files nothing.
DESCRIPTION="the core takes reports for an app with reports off"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/\n\s*&& info\.report_widget_enabled =>/ =>/'
TESTS="-p ruum-gateway --test app_origin"
PLACEHOLDER=0
