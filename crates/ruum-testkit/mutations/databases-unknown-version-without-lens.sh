# A database whose manifest version nobody knows is reported with the newest one, and the rebuild
# of its lens is left for later (card DBCOPY). Security rule: a column that became secret is hidden
# before the version counts.
CARD="DBCOPY"
DESCRIPTION="version_made does not wait for the lens"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/self\.deps\.masking\.manifest_applied\(tenant, node\)\.await\?;/self.deps.masking.manifest_changed(tenant, node).await?;/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_database_of_an_unknown_version_gets_the_newest_lens_first -- --exact"
PLACEHOLDER=0
