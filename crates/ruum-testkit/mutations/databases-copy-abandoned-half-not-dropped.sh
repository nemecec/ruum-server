# The next holder of a job does not drop what the tries before it made (card DBCOPY).
# Security rule: an abandoned half copy is dropped, never given out.
CARD="DBCOPY"
DESCRIPTION="the next try keeps the half-made databases of the job"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/self\.discard_all\(job, None\)\.await\?;//'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_server_killed_at_any_step_leaves_a_database_that_gets_ready -- --exact"
PLACEHOLDER=0
