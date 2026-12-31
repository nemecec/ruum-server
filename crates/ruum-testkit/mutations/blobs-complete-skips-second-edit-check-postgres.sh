# A completion checks edit only before it reads the chunks (card FILESAFE2). Rule: the access is
# checked again just before the commit.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres complete_upload_since does not check edit again after it read the chunks"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/(the access may end meanwhile\.\n) +self\.require\(ctx, target_node, Role::Edit\)\.await\?;\n/$1/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_access_that_ends_during_a_completion_counts -- --exact"
PLACEHOLDER=0
