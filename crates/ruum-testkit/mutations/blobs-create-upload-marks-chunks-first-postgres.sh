# create_upload marks chunk records before it locks the node of its target (card FILESAFE2). Rule:
# every transaction in this area locks nodes before chunks.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres create_upload marks chunks before it locks the node"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/node_row_with\(&mut tx, ctx\.tenant, target_node, " for key share"\)/node_row_with(\&mut tx, ctx.tenant, target_node, "")/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_lock_order_nodes_before_chunks -- --exact"
PLACEHOLDER=0
