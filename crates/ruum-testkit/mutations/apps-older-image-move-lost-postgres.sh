# The migration does not read the older rebuilds that never ended, so they stay two versions (card
# IMAGE-LIFE). Needs DATABASE_URL (eval
# "$(scripts/dev.sh env)").
DESCRIPTION="older rebuilds that did not end connect no images"
FILE="migrations/0078_app_release_order.sql"
PERL='s/a\.action = .app\.image_rebuilt./false/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::a_rebuild_of_the_release_before_splits_no_version -- --exact"
PLACEHOLDER=0
