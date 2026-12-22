# Card SQL-SAFE (deep review 1, SQL-7) mutation: a public query casts to the row type of any table.
# Security rule: a public query cannot name a table that is not public, also not through its row type.
CARD="SQL-SAFE"
DESCRIPTION="a public query casts to the row type of any table"
FILE="crates/ruum-core/src/databases/query/public_ast.rs"
PERL='s/&& !is_listed_postgres_type\(&text\)/&& text.is_empty()/'
TESTS="-p ruum-core --lib databases::query::public_ast::tests::casts_go_to_listed_types_only_on_postgres -- --exact"
PLACEHOLDER=0
