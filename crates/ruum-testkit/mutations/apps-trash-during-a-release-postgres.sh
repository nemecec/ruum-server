# A release goes on after its app went to the trash and a server of the release before ran the hook (card
# PUBLISH-2): the grants that it writes survive the trash and the restore. Needs DATABASE_URL.
DESCRIPTION="the fence of a release ignores a trash of the app"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/and d\.created_at > r\.started_at\)/and d.created_at > now())/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::a_trash_ends_the_fence_of_a_release_that_runs -- --exact"
PLACEHOLDER=0
