# own_upload marks an upload expired whatever its status is now (card FILESAFE2). Rule: only an open
# upload expires, also when a completion commits while the read waits.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres marks an upload expired although a completion committed first"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/(update uploads set status = \x27expired\x27 where tenant_id = \$1 and id = \$2) \\\n +and status = \x27open\x27/$1/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_the_expiry_keeps_a_completion_that_commits_first -- --exact"
PLACEHOLDER=0
