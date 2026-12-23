# The changes of a diff have no budget of bytes together (card FILES-SAFE, FILES-2). Rule: the size of a
# result does not depend on the contents; it lives longer than the slot of the diff.
DESCRIPTION="the result of a diff has no budget of bytes"
FILE="crates/ruum-core/src/versions/plugins.rs"
PERL='s/if self\.bytes \+ bytes > MAX_RESULT_BYTES \{/if false {/'
TESTS="-p ruum-core --lib versions::plugins::tests::a_result_has_a_budget_of_bytes -- --exact"
PLACEHOLDER=0
