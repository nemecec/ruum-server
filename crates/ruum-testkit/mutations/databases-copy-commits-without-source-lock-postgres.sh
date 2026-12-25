# Postgres commits a copy whose source lock broke during the commit (card DBCOPY). Rule: the
# copied history names exactly the migrations whose schema is in the copy. Needs DATABASE_URL.
CARD="DBCOPY"
DESCRIPTION="pg_finish_copy_job does not ask for the lock of the source"
FILE="crates/ruum-core/src/databases/copy_jobs.rs"
PERL='s/(insert_copy_rows\(&mut tx[\s\S]{0,80}?\}\n    \}\n)    finish\.source_was_locked\(\)\.await\?;/${1}/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::postgres_a_copy_commits_only_while_its_source_is_locked -- --exact"
PLACEHOLDER=0
