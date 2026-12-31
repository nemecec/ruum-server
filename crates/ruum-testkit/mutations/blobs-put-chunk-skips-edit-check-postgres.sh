# PgContentStore::put_chunk skips re-checking edit permission on the upload target (card
# FILESAFE2). Rule: chunk uploads require active edit permission on the live target node.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres put_chunk skips checking edit access on the target node"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/self\.require\(ctx, target_node, Role::Edit\)\.await\?;\n        \{\n            let mut tx/{\n            let mut tx/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_revoked_editor_cannot_put_chunk_or_verify -- --exact"
PLACEHOLDER=0
