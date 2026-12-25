# The commit of a copy does not ask whether its node was purged (card DBCOPY). Security rule: no
# copy of personal data lives longer than its row, also when a server of the previous release
# answered the purge. Needs DATABASE_URL.
CARD="DBCOPY"
DESCRIPTION="Postgres finish_copy_job commits for the tombstone of a purged node"
FILE="crates/ruum-core/src/databases/copy_jobs.rs"
PERL='s/and r\.id <> n\.id and r\.parent_id is null\) \\\n\s+for share of n/and r.id is null) \\\n         for share of n/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::postgres_a_purge_of_the_previous_release_keeps_a_running_job -- --exact"
PLACEHOLDER=0
