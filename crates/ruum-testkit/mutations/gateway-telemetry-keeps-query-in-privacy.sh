# Query strings are kept in browser telemetry URLs in privacy mode (card G-2). Security rule:
# docs/DESIGN.md 9.6, gateway.openapi.yaml /.ruum/v1/telemetry: URLs in privacy mode never keep
# query strings or fragments.
DESCRIPTION="query strings kept in privacy mode"
FILE="crates/ruum-gateway/src/telemetry.rs"
PERL='s/let clean = base\.split\(\[\x27\?\x27, \x27#\x27\]\)\.next\(\)\.unwrap_or_default\(\);/let clean = base;/'
TESTS="-p ruum-gateway --test browser_telemetry privacy_mode_strips_queries_ips_cookies_bodies_and_form_values_end_to_end -- --exact"
PLACEHOLDER=0
