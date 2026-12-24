# The Postgres finish_copy_job commit skips the database-clock lease expiry check (card DB-COPY).
# Security rule: a lease with the database's clock decides which server makes a copy, and a late
# server that lost its lease changes nothing. Needs DATABASE_URL.
DESCRIPTION="Postgres finish_copy_job drops 'lease_until > clock_timestamp()'"
FILE="crates/ruum-core/src/databases/copy_jobs.rs"
PERL='s/(ready_message = \$4, updated_at = now\(\) \\\n\s+where tenant_id = \$1 and node_id = \$2 \\\n\s+and state = \x27running\x27 and claim_token = \$3 \\\n\s+)and lease_until > clock_timestamp\(\)/${1}and true/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::postgres_copy_jobs_lease_fencing_and_trash -- --exact"
PLACEHOLDER=0
