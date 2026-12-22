# A publish that waited for the live switch goes on although the app went to the trash meanwhile (card
# PUBLISH-2): its grants survive the trash, and a restore brings the access back.
DESCRIPTION="no look at the trash under the live switch"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/if self\.deps\.nodes\.is_trashed\(&ctx, app\)\.await\? \{/if false {/'
TESTS="-p ruum-core --lib apps::bindings::tests::a_publish_that_waited_while_the_app_was_trashed_is_refused -- --exact"
PLACEHOLDER=0
