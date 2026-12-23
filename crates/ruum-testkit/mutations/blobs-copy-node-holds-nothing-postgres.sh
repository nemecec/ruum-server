# copyNode does not mark the chunks of the files that it copies (Postgres store; card FILES-SAFE,
# FILES-4). Rule: a copy marks the chunks before its transaction.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="copyNode does not hold the heads that it copies"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/crate::blobs::postgres::hold_heads\(&self\.pool, ctx\.tenant, &files\)\.await\?;/let _ = \&files;/'
TESTS="-p ruum-core --lib blobs::conformance::copy_node_holds_the_chunks_of_old_files -- --exact"
PLACEHOLDER=0
