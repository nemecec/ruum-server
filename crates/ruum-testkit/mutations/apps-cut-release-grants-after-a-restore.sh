# The repair of a cut release gives live grants back after the app was in the trash (card PUBLISH-2). Security
# rule: a restore brings no access back; a person publishes again (card B-1).
DESCRIPTION="the repair looks only whether the app is in the trash now"
FILE="crates/ruum-core/src/apps/deployments/runs.rs"
PERL='s/\.trashed_since\(tenant, app, run\.started_at\)/.trashed_since(tenant, app, crate::now())/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_cut_release_from_before_a_trash_gives_nothing_back -- --exact"
PLACEHOLDER=0
