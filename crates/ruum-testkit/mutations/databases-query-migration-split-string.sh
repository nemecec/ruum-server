# Card SQL-SAFE (Kimi review, round 2) mutation: a migration hides a catalog name in a string in parts.
# Security rule: a migration of a caller without manage reads no free-form text of the catalog; Postgres joins two string constants with a line break between them, so the check of names refuses them.
CARD="SQL-SAFE"
DESCRIPTION="a migration hides a catalog name in a string in parts"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/if splits_a_string\(engine, &sig, TEXT_LEVELS\)/if false/'
TESTS="-p ruum-core --lib databases::query::rules::migration_tests"
PLACEHOLDER=0
