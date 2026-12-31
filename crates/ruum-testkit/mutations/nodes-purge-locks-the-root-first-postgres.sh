# PgNodeStore::purge_root_as does not lock the nodes of the subtree in `id` order (card FILESAFE2).
# Rule: several nodes are locked in `id` order, before uploads and versions.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres purge locks the root before the other nodes of the subtree"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/"select 1 from nodes where tenant_id = \$1 and id = any\(\$2\) order by id for update",/"select 1 from nodes where tenant_id = \$1 and id = any(\$2)",/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_a_purge_locks_nodes_in_order_before_uploads_and_versions -- --exact"
PLACEHOLDER=0
