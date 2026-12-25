# A server that lost its lease still writes the name of a new engine database (card DBCOPY).
# Security rule: a late server that lost its lease makes and changes nothing. Needs DATABASE_URL.
CARD="DBCOPY"
DESCRIPTION="Postgres add_copy_engine_name drops 'lease_until > clock_timestamp()'"
FILE="crates/ruum-core/src/databases/copy_jobs.rs"
PERL='s/(engine_names = engine_names \|\| \$5::text, updated_at = now\(\) \\\n\s+where tenant_id = \$1 and node_id = \$2 \\\n\s+and state = \x27running\x27 and claim_token = \$3 \\\n\s+)and lease_until > clock_timestamp\(\)/${1}and true/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::postgres_jobs_are_fenced_by_their_lease -- --exact"
PLACEHOLDER=0
