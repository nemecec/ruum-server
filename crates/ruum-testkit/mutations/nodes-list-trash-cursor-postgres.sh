# `PgNodeStore::list_trash` emits an unsealed `t1.` cursor instead of a sealed cursor.
# Security rule: list cursors are sealed with `paging::seal_value` so hidden node IDs and
# timestamps are never disclosed in plaintext (`nodes/postgres.rs`).
DESCRIPTION="PgNodeStore::list_trash emits unsealed trash_cursor instead of paging::seal_value"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/crate::paging::seal_value\(&key, op, ctx, &p\)/rules::trash_cursor(from_micros(p.0), NodeId(p.1))/'
TESTS="-p ruum-core --lib nodes::conformance::postgres_stores_conform"
PLACEHOLDER=0
