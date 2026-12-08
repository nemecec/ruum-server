# Card V-1a mutation: moving a published item out of its project folder keeps its public tuple.
# Security rule: moving out of the project removes the item and its tuple in the same step.
DESCRIPTION="move out of the project keeps the public viewer tuple"
FILE="crates/ruum-core/src/publication/memory.rs"
PERL='s/self\.authz\.write\(all_updates\)\.await\?;/drop(all_updates);/'
TESTS="-p ruum-core --lib publication::tests::moving_out_of_project_or_trashing_removes_item_and_tuple -- --exact"
PLACEHOLDER=0
