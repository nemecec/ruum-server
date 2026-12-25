# The end of a purged job keeps a row that a server of the previous release wrote late (card
# DBCOPY). Security rule: no copy of personal data lives longer than its node.
CARD="DBCOPY"
DESCRIPTION="end_purged does not drop the database of the row"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/self\.drop_made\(tenant, target\)\.await\?;//'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_late_row_of_the_previous_release_does_not_outlive_the_purge -- --exact"
PLACEHOLDER=0
