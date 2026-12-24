# The core free-text scrubber skips IP addresses in server logs (card TELE-KEEP, backlog T-180).
# Security/privacy rule: IP addresses in backend server logs are replaced before storage.
DESCRIPTION="core free-text scrubber skips IP addresses"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/    ips\(text, &mut all\);/    if false { ips(text, &mut all); }/'
TESTS="-p ruum-core --lib telemetry::tests::server_logs_redact_ips_and_keep_code_paths -- --exact"
PLACEHOLDER=0
