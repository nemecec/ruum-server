# A purge does not drop what the job of the node named (card DBCOPY).
# Security rule: no copy of personal data lives longer than its row.
CARD="DBCOPY"
DESCRIPTION="drop_node forgets the half-made databases of the job"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/self\.purge_names\(&job, &\[\]\)\.await\?;//'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_purge_drops_the_half_made_copy -- --exact"
PLACEHOLDER=0
