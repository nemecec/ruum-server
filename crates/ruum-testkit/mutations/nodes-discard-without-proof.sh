# Card ERASE-1. Rule: a service removes a node that it made only while the journal can prove that nobody
# else touched it.
DESCRIPTION="a node older than the journal is discarded"
FILE="crates/ruum-core/src/nodes/rules.rs"
PERL='s/        \|\| node\.created_at < crate::now\(\) - crate::retention::JOURNAL_PROOF\n//'
TESTS="-p ruum-core --lib nodes::rules::tests::a_node_as_old_as_the_journal_is_not_discarded -- --exact"
PLACEHOLDER=0
