# The hourly look does not mark the databases that rows name (card DBCOPY). Rule: a database
# that was handed out is never dropped as an unknown one.
CARD="DBCOPY"
DESCRIPTION="the look for unknown databases sets no missing marks"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/self\.mark_known\(&\*engine\)\.await/Ok::<(), Error>(())/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_database_that_was_handed_out_is_never_dropped_as_unknown -- --exact"
PLACEHOLDER=0
