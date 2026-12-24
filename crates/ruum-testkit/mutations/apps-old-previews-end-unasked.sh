# The sweeper ends the previews that a server of the release before left in running, and their stored
# files go, although nobody turned that on (card PUBLISH-2).
DESCRIPTION="end_old_previews is ignored"
FILE="crates/ruum-core/src/apps/deployments/runs.rs"
PERL='s/let unleased = self\.deps\.config\.end_old_previews\.then_some\(PREVIEW_RUN_MAX\);/let unleased = Some(PREVIEW_RUN_MAX);/'
TESTS="-p ruum-core --lib apps::deployments::tests::old_stuck_previews_end_only_when_the_operator_says_so -- --exact"
PLACEHOLDER=0
