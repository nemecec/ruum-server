# A server whose clock is behind writes a release before older ones, so the sweep gives up a version
# that was live a moment ago (card IMAGE-LIFE). Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a release keeps the time of a server whose clock is behind"
FILE="migrations/0091_app_image_lifecycle.sql"
PERL='s/if newest >= new\.created_at then/if false then/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::releases_keep_their_order_when_the_clocks_of_servers_differ -- --exact"
PLACEHOLDER=0
