# Telemetry retention deletes stored records by default instead of running a dry run that counts
# (card TELE-KEEP, backlog T-323 / T-512). Safety rule: deletion must be off by default.
DESCRIPTION="telemetry retention deletes records by default"
FILE="crates/ruum-core/src/telemetry/retention.rs"
PERL='s/delete: false,/delete: true,/'
TESTS="-p ruum-core --lib telemetry::retention::tests::dry_run_by_default_counts_expired_records_without_deleting -- --exact"
PLACEHOLDER=0
