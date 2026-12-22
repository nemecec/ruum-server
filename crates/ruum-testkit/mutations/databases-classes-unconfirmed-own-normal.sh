# The own class of a column that no person confirmed is normal.
# Security rule: a column that no person confirmed counts as personal (DataClass, design 8.5), also
# where only its own class is asked (the change of a migration, `effective_class`).
DESCRIPTION="the own class of an unconfirmed column is normal"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/\.unwrap_or\(DataClass::Personal\)/.unwrap_or(DataClass::Normal)/'
TESTS="-p ruum-core --lib databases::classes::tests::new_columns_are_unconfirmed_and_personal -- --exact"
PLACEHOLDER=0
