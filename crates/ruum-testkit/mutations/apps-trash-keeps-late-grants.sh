# The trash ends the grants of an app without waiting for a release or a repair that runs (card
# PUBLISH-2): a grant that it writes late survives the trash, and a restore brings the access back.
DESCRIPTION="the trash hook has no second pass under the live switch"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/(\.lock_live_switch\(tenant, app, TRASH_SWITCH_WAIT\)\s*\.await\?;\s*)self\.end_all\(tenant, app\)\.await/$1Ok(())/'
TESTS="-p ruum-core --lib apps::bindings::tests::the_trash_ends_a_grant_that_a_running_release_wrote_late -- --exact"
PLACEHOLDER=0
