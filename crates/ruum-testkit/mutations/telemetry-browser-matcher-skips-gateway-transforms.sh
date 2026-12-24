# The browser matcher does not know what the gateway leaves of a secret (card TELE-KEEP, T-175).
# Rule: a part of a secret that the cleaning of the gateway split off is hidden too.
DESCRIPTION="the browser matcher has no gateway forms"
FILE="crates/ruum-core/src/telemetry/secrets.rs"
PERL='s/if form != v \{/if form != v \&\& v.is_empty() {/'
TESTS="-p ruum-core --lib telemetry::secrets::cut_tests::browser_matcher_catches_gateway_ip_and_cookie_split_secrets"
PLACEHOLDER=0
