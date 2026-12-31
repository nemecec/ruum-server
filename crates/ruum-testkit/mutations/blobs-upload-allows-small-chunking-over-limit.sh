# New uploads accept SMALL_CHUNKING above SMALL_TEXT_BYTES (card FILESAFE2). Rule: files larger
# than SMALL_TEXT_BYTES must use DEFAULT_CHUNKING.
DESCRIPTION="check_new_upload allows SMALL_CHUNKING above SMALL_TEXT_BYTES"
FILE="crates/ruum-core/src/blobs/logic.rs"
PERL='s/if params\.id == super::SMALL_CHUNKING\.id && req\.size > super::SMALL_TEXT_BYTES \{/if false \&\& params.id == super::SMALL_CHUNKING.id \&\& req.size > super::SMALL_TEXT_BYTES {/'
TESTS="-p ruum-core --lib blobs::logic::tests::check_new_upload_enforces_chunk_bounds_and_consistency -- --exact"
PLACEHOLDER=0
