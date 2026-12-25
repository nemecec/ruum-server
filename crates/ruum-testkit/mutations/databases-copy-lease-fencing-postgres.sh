# The commit of a job does not look at the end of its lease (card DBCOPY). Security rule: a lease
# with the database's clock decides which server makes a copy, and a late server changes nothing.
# Needs DATABASE_URL.
CARD="DBCOPY"
DESCRIPTION="Postgres finish_copy_job drops 'lease_until > clock_timestamp()'"
FILE="crates/ruum-core/src/databases/copy_jobs.rs"
PERL='s/(made_version = \$4, message = \$5, updated_at = now\(\) \\\n\s+where tenant_id = \$1 and node_id = \$2 \\\n\s+and state = \x27running\x27 and claim_token = \$3 \\\n\s+)and lease_until > clock_timestamp\(\)/${1}and true/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::postgres_jobs_are_fenced_by_their_lease -- --exact"
PLACEHOLDER=0
