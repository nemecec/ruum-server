# A write of a release does not lock the node of its app (card PUBLISH-2): a trash and its hook pass between
# the check of the record and the write, and the grant survives them. Needs DATABASE_URL.
DESCRIPTION="the fence of a release does not lock the app node"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/ for share of n"/"/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::a_trash_ends_the_fence_of_a_release_that_runs -- --exact"
PLACEHOLDER=0
