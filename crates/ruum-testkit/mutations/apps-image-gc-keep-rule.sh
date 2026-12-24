# The image sweep takes every earlier release for an old one, also the last 10 (card IMAGE-LIFE,
# decision 0011-2, backlogs T-304 and T-306).
DESCRIPTION="the image sweep gives up the last 10 releases"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/&& \(reclaimed \|\| !retained\.contains\(&d\.id\)\)/&& (reclaimed || !retained.is_empty())/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::fifty_publishes_succeed_under_quota_and_kept_versions_roll_back -- --exact"
PLACEHOLDER=0
