# abort_upload ends an upload whatever its status is now (card FILESAFE2). Rule: only an open upload
# can be aborted, also when a completion commits while the abort waits.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres abort_upload overwrites a completion that committed first"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/(update uploads set status = \x27aborted\x27 where tenant_id = \$1 and id = \$2) \\\n +and status = \x27open\x27/$1/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_an_abort_keeps_a_completion_that_commits_first -- --exact"
PLACEHOLDER=0
