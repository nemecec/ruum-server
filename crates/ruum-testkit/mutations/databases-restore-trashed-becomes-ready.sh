# restore_status ignores is_node_trashed and reports Ready (card DBSAFE).
# Rule: a restore that ends while its database is in the trash leaves it suspended with app
# access suspended for both targets.
CARD="DBSAFE"
DESCRIPTION="DatabaseProvider::restore_status ignores the trash"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/d\.store\.is_node_trashed\(tenant, node\)\.await\?/false/g'
TESTS="-p ruum-core --lib databases::backups::tests::restore_finishing_while_trashed_leaves_suspended_for_both_targets_and_untrash_resumes -- --exact"
PLACEHOLDER=0
