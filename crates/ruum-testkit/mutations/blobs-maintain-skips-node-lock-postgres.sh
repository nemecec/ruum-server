# PgContentStore::maintain prunes versions without locking their node rows first (card FILESAFE2).
# Rule: every transaction in this area locks nodes before versions.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres maintain skips locking nodes before pruning versions"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/select head_version from nodes where tenant_id = \$1 and id = \$2 \\\n                     for no key update/select head_version from nodes where tenant_id = \$1 and id = \$2/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_lock_order_nodes_before_versions -- --exact"
PLACEHOLDER=0
