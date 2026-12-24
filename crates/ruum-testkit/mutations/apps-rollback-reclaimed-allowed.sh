# A publish or rollback does not refuse a version whose image or files are deleted before it asks
# a person or changes anything (card IMAGE-LIFE).
DESCRIPTION="a rollback to a reclaimed version is not refused at once"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/if dep\.artifacts_reclaimed_at\.is_some\(\) (\{\s*return Err\(super::image_gc::version_reclaimed\(dep\.id\)\);\s*\}\s*\/\/ A person goes live)/if false $1/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::fifty_publishes_succeed_under_quota_and_kept_versions_roll_back -- --exact"
PLACEHOLDER=0
