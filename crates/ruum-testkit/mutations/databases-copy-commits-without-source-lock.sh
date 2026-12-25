# A copy is committed after the lock of its source was lost (card DBCOPY). Rule: no migration of
# the source runs between its copy and the rows of the copy.
CARD="DBCOPY"
DESCRIPTION="the commit does not ask for the lock of the source"
FILE="crates/ruum-core/src/databases/copy_jobs.rs"
PERL='s/if held \{/if held || true {/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_server_that_lost_the_lock_of_the_source_stops -- --exact"
PLACEHOLDER=0
