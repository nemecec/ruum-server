# The Postgres node store copies large folders without a limit.
# Rule: a large copy takes a turn (nodes/large.rs).
DESCRIPTION="The Postgres store takes no turn for a large copy"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/let _large = self\.large\.take_in\(ctx, held, sources\.len\(\)\)\?;//'
TESTS="-p ruum-core --lib nodes::conformance::postgres_stores_conform"
PLACEHOLDER=0
