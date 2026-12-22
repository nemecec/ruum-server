# Tree changes wait for each other with a connection each (Kimi, TREE1-TREE-1). Security rule: one
# tenant cannot take all connections of the pool.
DESCRIPTION="waiting tree changes fill the pool"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/let turn = self\.tree_turns\.take\(ctx\.tenant\)\.await\?;/let turn = TreeTurns::default().take(ctx.tenant).await?;/'
TESTS="-p ruum-core --lib nodes::conformance::races::waiting_tree_changes_leave_the_pool_free -- --exact"
PLACEHOLDER=0
