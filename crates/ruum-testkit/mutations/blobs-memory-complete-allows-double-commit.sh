# MemoryContentStore::complete_upload_since allows two concurrent completions of one upload to
# run together (card FILESAFE2). Rule: at most one completion of an upload runs at a time.
DESCRIPTION="Memory complete_upload_since does not reject a concurrent completion of the same upload"
FILE="crates/ruum-core/src/blobs/memory.rs"
PERL='s/if !st\.completing\.insert\(id\) \{/if false \&\& !st.completing.insert(id) {/'
TESTS="-p ruum-core --lib blobs::conformance::memory_concurrent_complete_upload_commits_once -- --exact"
PLACEHOLDER=0
