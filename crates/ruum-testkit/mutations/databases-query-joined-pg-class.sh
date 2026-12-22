# Card SQL-SAFE (deep review 1) mutation: a whole row of pg_class comes through the alias of a join in parentheses.
# Security rule: the raw bounds of a partition (relpartbound) are values of the partition key: no query of a caller without manage reads them.
CARD="SQL-SAFE"
DESCRIPTION="a whole row of pg_class comes through the alias of a join in parentheses"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/ \|\| in_joined_table\(sig, start\)//'
TESTS="-p ruum-core --lib databases::query::rules"
PLACEHOLDER=0
