# A stored row of the permission outbox names a relationship twice (TREE-1, integration of run 45).
# Security rule: after a rollback no row holds the removals of a tenant back for ever.
DESCRIPTION="a stored row names one relationship twice"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/let updates = last_of_each\(updates\.to_vec\(\)\);/let updates = updates.to_vec();/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_stored_row_names_each_relationship_once -- --exact"
PLACEHOLDER=0
