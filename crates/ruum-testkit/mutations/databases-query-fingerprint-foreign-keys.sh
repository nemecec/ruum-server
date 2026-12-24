# The fingerprint of an approval leaves out the tables that refer to a named one (card A2W).
# Security rule: a foreign key that deletes other rows than at the request asks again.
DESCRIPTION="the fingerprint does not follow foreign keys"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/ \|\| t\.foreign_keys\.iter\(\)\.any\(refers\)/ || { let _ = \&refers; false }/'
TESTS="-p ruum-core --lib databases::query::agent_statements::tests::the_fingerprint_follows_the_tables_of_the_statement -- --exact"
PLACEHOLDER=0
