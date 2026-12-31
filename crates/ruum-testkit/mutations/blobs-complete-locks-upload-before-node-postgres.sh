# PgContentStore::complete_upload_since locks uploads before nodes (card FILESAFE2). Rule: every
# transaction in this area locks nodes before uploads before versions.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres complete_upload_since locks uploads before nodes"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/(let locked_target = match &up\.target \{.*?\};\n        \/\/ Lock the upload row, so two completions of one upload never both make a version\.\n        )(let up_row: Option<\(String, OffsetDateTime\)> = sqlx::query_as\(.*?\)\.await\?;)/$2\n        $1/s'
TESTS="-p ruum-core --lib blobs::conformance::postgres_lock_order_nodes_before_uploads -- --exact"
PLACEHOLDER=0
