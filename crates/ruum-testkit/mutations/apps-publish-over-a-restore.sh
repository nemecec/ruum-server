# A publish that waited for the live switch while the app went to the trash and came back goes on (card
# PUBLISH-2): the access that the trash ended is back, and nobody asked for it after the restore.
DESCRIPTION="a waiting publish looks only whether the app is in the trash now"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/let trashed = now \|\|/let trashed = now || false \&\&/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_publish_that_waited_while_the_app_was_trashed_is_refused -- --exact"
PLACEHOLDER=0
