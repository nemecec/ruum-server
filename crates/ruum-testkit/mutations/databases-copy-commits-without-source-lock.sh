# A copy is committed after the lock of its source was lost (card DBCOPY). Rule: no migration of
# the source runs between its copy and the rows of the copy.
CARD="DBCOPY"
DESCRIPTION="may_commit does not ask for the lock of the source"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/if let Some\(lock\) = source\n\s+&& !lock\.held\(\)\.await/if let Some(lock) = source\n            \&\& { let _ = lock; false }/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_server_that_lost_the_lock_of_the_source_stops -- --exact"
PLACEHOLDER=0
