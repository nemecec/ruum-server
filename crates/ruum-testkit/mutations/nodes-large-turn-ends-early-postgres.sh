# A large move gives its place back before it checks its targets.
# Rule: a large operation holds its turn until it ends (nodes/large.rs).
DESCRIPTION="The Postgres store drops the turn of a large move or restore at once"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/let turn = self\.large\.take\(ctx, targets\.len\(\)\)\?;/let turn = self.large.take(ctx, targets.len())?.and(None::<super::large::LargeTurn>);/g'
TESTS="-p ruum-core --lib nodes::conformance::races::postgres_a_large_operation_holds_its_place"
PLACEHOLDER=0
