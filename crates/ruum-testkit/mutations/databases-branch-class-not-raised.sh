# A class that becomes stricter on the live database does not reach its masked branches, whose data
# is older than the class (card MAIL-1, DATABASES-4).
DESCRIPTION="the masked branches of a database keep their weaker class"
FILE="crates/ruum-core/src/databases/classes/kept.rs"
PERL='s/if row\.branch_of != Some\(source\) \{/if row.branch_of == Some(source) {/'
TESTS="-p ruum-core --lib databases::branches::tests::a_stricter_class_of_the_source_reaches_its_masked_branch -- --exact"
PLACEHOLDER=0
