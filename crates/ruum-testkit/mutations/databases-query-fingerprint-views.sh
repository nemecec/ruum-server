# The fingerprint of an approval leaves out the tables below a view (card A2W, review).
# Security rule: a write to a view changes the table below it.
DESCRIPTION="the fingerprint does not follow a view"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/words\.extend\(rules::statement_words\(engine, &v\.sql\)\);/let _ = v;/'
TESTS="-p ruum-core --lib databases::query::agent_statements::tests::the_fingerprint_follows_a_view_to_its_tables -- --exact"
PLACEHOLDER=0
