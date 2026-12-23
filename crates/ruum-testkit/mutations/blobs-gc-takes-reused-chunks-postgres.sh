# The sweep of the garbage collection deletes a candidate without a second look (Postgres store; card
# FILES-SAFE, FILES-4). Rule: a chunk that a write uses again during a sweep stays.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres sweep deletes chunks that were marked meanwhile"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/if still_old\.is_none\(\) \{/if false \&\& still_old.is_none() {/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_a_sweep_spares_reused_chunks -- --exact"
PLACEHOLDER=0
