# A database restored into a new node gets no mark (card DBCOPY). Rule: a database that was
# handed out is never dropped as an unknown one.
CARD="DBCOPY"
DESCRIPTION="the restore into a new node does not mark its database"
FILE="crates/ruum-core/src/databases/backups.rs"
PERL='s/engine\.mark_in_use\(&made\.database\)\.await/Ok::<(), EngineError>(())/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_database_that_was_handed_out_is_never_dropped_as_unknown -- --exact"
PLACEHOLDER=0
