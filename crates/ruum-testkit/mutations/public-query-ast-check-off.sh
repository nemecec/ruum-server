# Card PUBQ-2 (T-249) mutation: `check_public_query_here` skips the parser-based AST allow-list
# check (`public_ast::check_public_statement`), letting non-public tables and SQL escapes pass.
# Security rule: public database queries must pass the fail-closed sqlparser AST allow-list check
# on both Postgres and SQLite.
CARD="PUBQ-2"
DESCRIPTION="public query path skips the sqlparser AST public-schema allow-list check"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/super::public_ast::check_public_statement\(engine, statement, allowed_tables\)/Ok(())/'
TESTS="-p ruum-core --lib databases::query::rules::tests::public_query_allows_only_public_schema_tables_and_blocks_catalogs_and_non_public -- --exact"
PLACEHOLDER=0
