# The image sweep drops the last 10 retained previous releases from its keep rule (card IMAGE-LIFE,
# decision 0011-2, backlogs T-304 and T-306).
DESCRIPTION="image_deployments drops retained previous releases from keep"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/\|\| retained\.contains\(&d\.id\)\n(\s*)\|\| running_slot/|| (false && retained.contains(&d.id))\n$1|| running_slot/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::fifty_publishes_succeed_under_quota_and_kept_versions_roll_back -- --exact"
PLACEHOLDER=0
