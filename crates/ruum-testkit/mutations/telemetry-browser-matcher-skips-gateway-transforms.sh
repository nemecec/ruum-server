# The browser secret matcher skips gateway-transformed secret forms (card TELE-KEEP, backlog T-175).
# Security rule: gateway IP/cookie/query redaction must not split a secret before core matching.
DESCRIPTION="browser secret matcher skips gateway-transformed forms"
FILE="crates/ruum-core/src/telemetry/secrets.rs"
PERL='s/if browser_forms \{/if false \&\& browser_forms {/'
TESTS="-p ruum-core --lib telemetry::secrets::cut_tests::browser_matcher_catches_gateway_ip_and_cookie_split_secrets -- --exact"
PLACEHOLDER=0
