# A catalog sync does not wait for a restore: a catalog from before the restore clears the classes
# that the restore kept (card MAIL-1, DATABASES-2).
DESCRIPTION="a catalog sync runs next to a restore"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/\.lock_migrations\(tenant, node, super::migrations::SWEEP_LOCK_WAIT\)\s+\.await\?;/.lock_migrations(tenant, node, super::migrations::SWEEP_LOCK_WAIT).await.ok();/'
TESTS="-p ruum-core --lib databases::classes::tests::a_sync_leaves_a_database_alone_while_a_restore_holds_it -- --exact"
PLACEHOLDER=0
