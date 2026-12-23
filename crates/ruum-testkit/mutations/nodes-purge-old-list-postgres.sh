# A purge deletes the items that it listed before the lock (card TREE-1, FILES-7): an item that a
# member restored into another folder meanwhile is deleted with its versions.
DESCRIPTION="the Postgres purge deletes a list read before the lock"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/for r in before \{/for r in before.clone() {/; s/let rows = subtree\(&mut t\.tx, ctx\.tenant, id, false\)\.await\?;/let rows = before;/'
TESTS="-p ruum-core --lib nodes::conformance::races::postgres_a_purge_spares_a_restored_item -- --exact"
PLACEHOLDER=0
