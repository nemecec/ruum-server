# The delete of the rows of a database deletes a running job (card DBCOPY). Security rule: the job,
# which alone knows the names of its databases, stays until they are gone. Needs DATABASE_URL.
CARD="DBCOPY"
DESCRIPTION="Postgres delete drops a running copy job"
FILE="crates/ruum-core/src/databases/mod.rs"
PERL='s/(delete from database_copy_jobs where tenant_id = \$1 and node_id = \$2) \\\n\s+and state <> \x27running\x27/${1}/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::postgres_a_purge_of_the_previous_release_keeps_a_running_job -- --exact"
PLACEHOLDER=0
