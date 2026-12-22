# Card SQL-SAFE (deep review 1, SQL-4) mutation: agents run EXPLAIN.
# Security rule: a plan holds the constants of views, policies and defaults, so agents and people without manage get none.
CARD="SQL-SAFE"
DESCRIPTION="agents run EXPLAIN"
FILE="crates/ruum-core/src/databases/query/rules.rs"
PERL='s/if keyword\(first\)\.as_deref\(\) == Some\("EXPLAIN"\)/if false/'
TESTS="-p ruum-core --lib databases::query::rules::tests::free_form_catalog_text_is_found -- --exact"
PLACEHOLDER=0
