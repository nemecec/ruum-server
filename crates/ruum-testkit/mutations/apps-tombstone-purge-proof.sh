# The sweep takes every missing app for a purged one, so a wrong or restored database erases live
# images past the brake (card IMAGE-LIFE, backlog T-301).
DESCRIPTION="the sweep erases missing apps without a tombstone"
FILE="crates/ruum-core/src/apps/image_gc.rs"
PERL='s/Ok\(None\) => \{(\s*)ghost_apps\.insert\(\*repo\);/Ok(None) => {$1tombstoned.insert(*repo);/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::tombstone_erasure_is_off_by_default_and_bypasses_brake_when_enabled -- --exact"
PLACEHOLDER=0
