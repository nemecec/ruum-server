# The Postgres node store moves and restores large folders without a limit.
# Rule: a large move or restore into another folder takes a turn (nodes/large.rs).
DESCRIPTION="The Postgres store takes no turn for a large move or restore"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/self\.large\.take(?:_in)?\(ctx, (?:held, )?targets\.len\(\)\)\?/None::<super::large::LargeTurn>/g'
TESTS="-p ruum-core --lib nodes::conformance::postgres_stores_conform"
PLACEHOLDER=0
