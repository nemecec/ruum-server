# Fingerprints without a group do not count for the lookup limit of a batch (card TELE-KEEP, Kimi
# review, finding 4). Security rule: one tenant's batch must not load the shared database without
# a limit while the admission lock is busy.
DESCRIPTION="timed-out fingerprints do not count for the group lookup limit"
FILE="crates/ruum-core/src/telemetry/errors.rs"
PERL='s/targets\.len\(\) \+ unrouted\.len\(\) >= MAX_ROUTED_PER_BATCH/targets.len() >= MAX_ROUTED_PER_BATCH/'
TESTS="-p ruum-core --lib issues::tests::monitoring::admission_timeout_keeps_the_limit_of_group_lookups -- --exact"
PLACEHOLDER=0
