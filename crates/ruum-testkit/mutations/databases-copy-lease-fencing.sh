# A late server that lost its lease still passes the memory copy-job lease check (card DB-COPY).
# Security rule: a late server that lost its lease changes nothing.
DESCRIPTION="copy job lease check ignores claim_token"
FILE="crates/ruum-core/src/databases/copy_jobs.rs"
PERL='s/&& self\.claim_token == Some\(token\)/&& true/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::late_server_that_lost_its_lease_changes_nothing -- --exact"
PLACEHOLDER=0
