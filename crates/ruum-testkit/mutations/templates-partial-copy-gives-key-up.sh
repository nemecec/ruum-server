# A copy to a template that a full plan stopped, and that stays because its author may not delete it,
# gives its idempotency key up (card SMALL-48): each retry leaves one more partial copy.
DESCRIPTION="a partial template copy does not keep the idempotency key"
FILE="crates/ruum-core/src/templates/create.rs"
PERL='s/if e\.to_api\(\)\.code\.is_full_plan\(\) \{/if false \&\& e.to_api().code.is_full_plan() {/'
TESTS="-p ruum-core --lib templates::tests::a_partial_copy_that_stays_keeps_the_key_of_a_full_plan -- --exact"
PLACEHOLDER=0
