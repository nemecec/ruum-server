# Card CORE-3 (T-258) mutation: a public query may call every function that no deny-list names.
# Security rule: public SQL calls only the functions on the engine's allow-list; on SQLite this is
# the only line.
CARD="CORE-3"
DESCRIPTION="public queries call functions outside the allow-list"
FILE="crates/ruum-core/src/databases/query/public_ast.rs"
PERL='s/if !public_functions::is_allowed\(/if false \&\& !public_functions::is_allowed(/'
TESTS="-p ruum-core --lib databases::query::public_ast::tests::only_listed_functions_run_on_postgres_and_sqlite -- --exact"
PLACEHOLDER=0
