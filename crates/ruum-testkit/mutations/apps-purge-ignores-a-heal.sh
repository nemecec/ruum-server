# The purge of an app does not wait for a running rebuild of its lost image (card APP-HEAL): the
# image is pushed after the purge.
DESCRIPTION="the purge of an app ignores a running image rebuild"
FILE="crates/ruum-core/src/apps/image_gc.rs"
PERL='s/if (self\.deps\.store\.image_heal_running\(tenant, app\)\.await\?)/if false \&\& $1/'
TESTS="-p ruum-core --lib apps::deployments::tests::image_tests::heal_tests::a_purge_and_a_rebuild_leave_no_image -- --exact"
PLACEHOLDER=0
