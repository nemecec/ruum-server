# Card PRIV-1 (PV-10, reviews). Security rule: a view over the limits, whose definition was not read, has
# only restricted columns.
DESCRIPTION="a published view that was not read keeps its classes"
FILE="crates/ruum-core/src/databases/query/postgres_mask.rs"
PERL='s/if view\.sql\.is_empty\(\) \{/if false \&\& view.sql.is_empty() {/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::view_tests"
PLACEHOLDER=0
