# A purge ends while a server still makes the copy: the job, which alone knows the name, is gone
# (card DBCOPY). Security rule: no copy of personal data lives longer than its row.
CARD="DBCOPY"
DESCRIPTION="the memory store deletes a running job on a purge"
FILE="crates/ruum-core/src/databases/copy_jobs.rs"
PERL='s/None => job\.state != CopyJobState::Running,/None => true,/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_purge_waits_for_the_job_and_leaves_no_copy -- --exact"
PLACEHOLDER=0
