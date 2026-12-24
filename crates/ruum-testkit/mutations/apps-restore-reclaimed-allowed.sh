# restoreVersion, and a publish that a person approved, go on with a version whose image or files are
# deleted (card IMAGE-LIFE).
DESCRIPTION="a restore of a reclaimed version is not refused"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/if dep\.artifacts_reclaimed_at\.is_some\(\) (\{\s*return Err\(super::image_gc::version_reclaimed\(dep\.id\)\);\s*\}\s*let manifest = dep)/if false $1/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::fifty_publishes_succeed_under_quota_and_kept_versions_roll_back -- --exact"
PLACEHOLDER=0
