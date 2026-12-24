# Tombstone-backed erasure defaults to enabled instead of off/count-only (card IMAGE-LIFE, Rule 3,
# backlog T-301).
DESCRIPTION="tombstone_erase defaults to true instead of false"
FILE="crates/ruum-core/src/apps/mod.rs"
PERL='s/tombstone_erase: false,/tombstone_erase: true,/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::tombstone_erasure_is_off_by_default_and_bypasses_brake_when_enabled -- --exact"
PLACEHOLDER=0
