# A late server still passes the lease check of the memory store (card DBCOPY).
# Security rule: a late server that lost its lease changes nothing.
CARD="DBCOPY"
DESCRIPTION="the lease check of a job ignores claim_token"
FILE="crates/ruum-core/src/databases/copy_jobs.rs"
PERL='s/&& self\.claim_token == Some\(token\)/&& { let _ = token; true }/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::memory_jobs_are_fenced_by_their_lease -- --exact"
PLACEHOLDER=0
