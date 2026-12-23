# A release that lost its record restores the live databases (card PUBLISH-2): what the live app wrote since
# another server took the release over is gone.
DESCRIPTION="a failed release does not look whether its record is its own"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/held_run = guard\.hold\(\)\.await;/held_run = Some(store::LiveSwitchLock::unheld());/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::a_release_that_lost_its_record_restores_no_database -- --exact"
PLACEHOLDER=0
