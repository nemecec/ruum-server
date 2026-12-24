# A copy uses the chunks of a head that nothing marked lately (card FILES-SAFE, FILES-4). Rule: a copy
# uses only chunks that a garbage collection at the same time leaves.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="copy_head does not check the marks of the chunks"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/if fresh != hashes\.len\(\) as i64 \{/if fresh < 0 {/'
TESTS="-p ruum-core --lib blobs::conformance::a_copy_uses_only_chunks_that_a_collection_leaves -- --exact"
PLACEHOLDER=0
