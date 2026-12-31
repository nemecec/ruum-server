# get_typed_node_status ignores migration_lock_held (card DBSAFE).
# Rule: a status question or the reconciler never turns updating into ready while a migration
# still holds its lock across servers.
CARD="DBSAFE"
DESCRIPTION="get_typed_node_status ignores migration_lock_held"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/&& store\.migration_lock_held\(tenant, node\)\.await\?/\&\& false \&\& store.migration_lock_held(tenant, node).await?/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::reconciler_preserves_updating_during_migration_and_lens_rebuild_across_servers -- --exact"
PLACEHOLDER=0
