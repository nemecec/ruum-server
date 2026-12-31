# MemoryContentStore::put_chunk skips re-checking edit permission on the upload target (card
# FILESAFE2). Rule: chunk uploads require active edit permission on the live target node.
DESCRIPTION="Memory put_chunk skips checking edit access on the target node"
FILE="crates/ruum-core/src/blobs/memory.rs"
PERL='s/self\.check_upload_target\(ctx, &u\.target\)\.await\?;\n        logic::check_chunk/logic::check_chunk/'
TESTS="-p ruum-core --lib blobs::conformance::memory_revoked_editor_cannot_put_chunk_or_verify -- --exact"
PLACEHOLDER=0
