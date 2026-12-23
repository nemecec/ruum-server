# The record of a cut release ends while its app is in the trash (card PUBLISH-2): after the restore nobody
# learns that the release changed a live database.
DESCRIPTION="an app in the trash counts as told"
FILE="crates/ruum-core/src/apps/deployments/runs.rs"
PERL='s/return Err\(Error::Internal\(\s*\"no monitoring folder for the issue of a release that was cut off\"\.into\(\),?\s*\)\);/return Ok(());/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::migrations_of_a_cut_release_open_one_issue -- --exact"
PLACEHOLDER=0
