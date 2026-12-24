# A full IPv6 address with one more group (a port, the end of a word) is not found (card TELE-KEEP,
# review, finding 1; backlog T-180). Privacy rule: IP addresses in server logs are replaced.
DESCRIPTION="a full IPv6 address next to one more group stays in the log"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/if from\.is_some\(\) \|\| to\.is_some\(\) \{/if false \&\& (from.is_some() || to.is_some()) {/'
TESTS="-p ruum-core --lib telemetry::tests::server_logs_redact_ips_and_keep_code_paths -- --exact"
PLACEHOLDER=0
