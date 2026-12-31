# get_typed_node_status ignores has_lens_pending (card DBSAFE).
# Rule: a status question or the reconciler never turns updating into ready while masking views
# are unbuilt.
CARD="DBSAFE"
DESCRIPTION="get_typed_node_status ignores has_lens_pending"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/let pending = store\.has_lens_pending\(tenant, node\)\.await\?;/let pending = false \&\& store.has_lens_pending(tenant, node).await?;/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::reconciler_preserves_updating_during_migration_and_lens_rebuild_across_servers -- --exact"
PLACEHOLDER=0
