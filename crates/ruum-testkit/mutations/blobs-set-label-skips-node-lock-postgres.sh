# PgContentStore::set_label locks versions without locking the node row first (card FILESAFE2).
# Rule: every transaction in this area locks nodes before versions.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres set_label reads the node row without locking it before versions"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/\/\/ Lock order \(module docs\): `nodes` before `versions` before journal\.\n        let n = node_row\(&mut tx, ctx\.tenant, node, true\)\.await\?;/\/\/ Lock order (module docs): `nodes` before `versions` before journal.\n        let n = node_row(\&mut tx, ctx.tenant, node, false).await?;/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_lock_order_nodes_before_versions -- --exact"
PLACEHOLDER=0
