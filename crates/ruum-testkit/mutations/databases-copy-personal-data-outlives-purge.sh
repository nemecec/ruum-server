# Purging a node while provisioning skips dropping unregistered engine copies of that node
# (card DB-COPY). Security rule: no copy of personal data lives longer than its row.
DESCRIPTION="drop_node queries wrong node_id when dropping unregistered copies on purge"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/\.list_databases\(Some\(tenant\.0\), Some\(node\.0\)\)/.list_databases(Some(tenant.0), Some(NodeId::new().0))/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::no_copy_of_personal_data_lives_longer_than_its_row -- --exact"
PLACEHOLDER=0
