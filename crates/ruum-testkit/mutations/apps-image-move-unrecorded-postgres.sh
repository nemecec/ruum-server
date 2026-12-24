# The move of a release to a rebuilt image is not recorded with it, so a server that stops before the end
# of the rebuild leaves two versions (card IMAGE-LIFE). Needs DATABASE_URL (eval
# "$(scripts/dev.sh env)").
DESCRIPTION="the trigger does not record the image that a release moved to"
FILE="migrations/0091_app_image_lifecycle.sql"
PERL='s/set moved_to = new\.image_digest/set moved_to = null/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::a_rebuild_of_the_release_before_splits_no_version -- --exact"
PLACEHOLDER=0
