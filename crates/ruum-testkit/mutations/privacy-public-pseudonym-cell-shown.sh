# Card PRIV-1 (PV-10). Security rule: no cell of a public answer holds a pseudonym.
DESCRIPTION="the public lens passes a pseudonym in a normal column on"
FILE="crates/ruum-core/src/databases/query/postgres_mask.rs"
PERL='s/if holds_pseudonym\(cell\) \{/if false \&\& holds_pseudonym(cell) {/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::view_tests::the_public_lens_hides_a_pseudonym_in_a_normal_column -- --exact"
PLACEHOLDER=0
