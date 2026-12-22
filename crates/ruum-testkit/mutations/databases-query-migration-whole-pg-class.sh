# Card SQL-SAFE (deep review 1, SQL-8) mutation: a migration of a caller without manage copies whole rows of pg_class.
# Security rule: the raw bounds of a partition (relpartbound) are values of the partition key: no query and no migration of a caller without manage reads them.
CARD="SQL-SAFE"
DESCRIPTION="a migration of a caller without manage copies whole rows of pg_class"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/if migration_reads_whole_pg_class\(engine, &sig, TEXT_LEVELS\)/if false/'
TESTS="-p ruum-core --lib databases::query::rules::migration_tests"
PLACEHOLDER=0
