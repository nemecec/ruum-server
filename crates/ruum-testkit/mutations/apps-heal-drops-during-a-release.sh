# The staging check's drop deletes the live image without the app's live switch (card APP-HEAL): a
# release that has just checked its image goes live with an image that is gone.
DESCRIPTION="the staging check deletes a live image while a release runs"
FILE="crates/ruum-core/src/apps/image_heal.rs"
PERL='s/let _switch = self\n\s*\.lock_live_switch_within\(tenant, app, super::image_gc::SWEEP_SWITCH_WAIT\)\n\s*\.await\?;//'
TESTS="-p ruum-core --lib apps::deployments::tests::image_tests::heal_tests::the_check_drops_only_an_image_that_can_come_back -- --exact"
PLACEHOLDER=0
