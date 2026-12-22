# Card SQL-SAFE (deep review 1, SQL-1) mutation: a statement with nested IN (...) reaches the parser.
# Security rule: one short statement never keeps a core of the server busy: the work of the parser is bounded before it starts.
CARD="SQL-SAFE"
DESCRIPTION="a statement with nested IN (...) reaches the parser"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/work <= PARSE_WORK_LIMIT\.max\(/true || work <= PARSE_WORK_LIMIT.max(/'
TESTS="-p ruum-core --lib databases::query::rules::tests::nested_speculative_parses_are_refused_before_the_parser -- --exact"
PLACEHOLDER=0
