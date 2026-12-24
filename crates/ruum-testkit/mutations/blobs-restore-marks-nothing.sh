# A restore and a copy do not mark the chunks that they use again (in-memory store; card FILES-SAFE,
# FILES-4). Rule: a write that reuses chunks marks them first.
DESCRIPTION="the in-memory restore and copy use chunks without a mark"
FILE="crates/ruum-core/src/blobs/memory.rs"
PERL='s/if st\.touch\(tenant, &hashes, crate::now\(\)\) \{/if st.touch(tenant, \&hashes[..0], crate::now()) {/'
TESTS="-p ruum-core --lib blobs::tests::a_restore_and_a_copy_mark_the_chunks -- --exact"
PLACEHOLDER=0
