# putContent looks which chunks exist before it marks them (Postgres store; card FILES-SAFE, FILES-4).
# Rule: a write marks the chunks first, so it waits for a sweep that deletes one of them.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="putContent does not mark the chunks that it reuses"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/mark_chunks\(&mut tx, tenant, &logic::distinct\(&manifest\.chunks\)\)\.await\?;/let _ = mark_chunks;/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_a_sweep_spares_reused_chunks -- --exact"
PLACEHOLDER=0
