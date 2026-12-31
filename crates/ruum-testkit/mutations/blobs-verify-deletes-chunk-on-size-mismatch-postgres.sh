# verify_content marks an intact chunk for record removal when the client sends a wrong chunk size
# (Postgres store; card FILESAFE2). Rule: no chunk record is deleted because of a client-declared
# size mismatch. Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="verify_content returns the chunk hash for deletion on client size mismatch (Postgres)"
FILE="crates/ruum-core/src/blobs/logic.rs"
PERL='s/send each chunk with its exact byte length",\n                \),\n                vec!\[\],/send each chunk with its exact byte length",\n                ),\n                vec![c.hash],/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_client_size_mismatch_keeps_chunks_and_repairs_damaged -- --exact"
PLACEHOLDER=0
