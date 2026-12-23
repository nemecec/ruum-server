# The sweep of the garbage collection deletes a candidate without a second look (in-memory store; card
# FILES-SAFE, FILES-4). Rule: a chunk that a write uses again during a sweep stays.
DESCRIPTION="the in-memory sweep deletes chunks that were marked meanwhile"
FILE="crates/ruum-core/src/blobs/memory.rs"
PERL='s/if !still_old \{/if false \&\& !still_old {/'
TESTS="-p ruum-core --lib blobs::conformance::memory_a_sweep_spares_reused_chunks -- --exact"
PLACEHOLDER=0
