# A restore does not lock the version that it restores (Postgres store; card FILES-SAFE, FILES-4). Rule:
# the retention cannot delete a version, and free its chunks, while a restore uses it.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres restore reads its source without a lock"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/let src = version_row\(&mut tx, ctx\.tenant, node, version, true\)/let src = version_row(\&mut tx, ctx.tenant, node, version, false)/'
TESTS="-p ruum-core --lib blobs::conformance::a_restore_of_a_version_that_goes_is_a_404 -- --exact"
PLACEHOLDER=0
