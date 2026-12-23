# The node store does not say that its change is committed (card IDEMP-1, WEB-4). Rule: a failed answer
# after the commit never lets a retry make a second item. Needs DATABASE_URL.
DESCRIPTION="the commit of the node store says nothing"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/^\s*crate::identity::idempotency::store_committed\(\);\n//m'
TESTS="-p ruum-core --lib nodes::conformance::committed::postgres_every_change_says_that_it_is_committed"
PLACEHOLDER=0
