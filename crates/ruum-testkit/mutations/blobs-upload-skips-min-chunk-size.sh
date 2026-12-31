# New uploads skip the minimum chunk size on non-final chunks (card FILESAFE2). Rule: every
# non-final chunk in a new upload must be at least the chunking set's `min_size`.
DESCRIPTION="check_new_upload skips params.min_size on non-final chunks"
FILE="crates/ruum-core/src/blobs/logic.rs"
PERL='s/if i < last && c\.size < params\.min_size \{/if false \&\& i < last \&\& c.size < params.min_size {/'
TESTS="-p ruum-core --lib blobs::logic::tests::check_new_upload_enforces_chunk_bounds_and_consistency -- --exact"
PLACEHOLDER=0
