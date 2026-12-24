# A rebuilt image counts as another version than the lost one, so one of the last 10 falls out when a
# server of the release before rebuilt it (card IMAGE-LIFE). Needs DATABASE_URL (eval
# "$(scripts/dev.sh env)").
DESCRIPTION="the images that a rebuild connects are different versions (Postgres store)"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/images as \(select app_node_id, digest, min\(other\) as content/images as (select app_node_id, digest, digest as content/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::a_rebuild_of_the_release_before_splits_no_version -- --exact"
PLACEHOLDER=0
