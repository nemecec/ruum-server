# Rule: a comparison reads the content that it selected (Postgres store; card DIFF-1).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a diff does not check the content that it reads (Postgres)"
FILE="crates/ruum-core/src/versions/diff.rs"
PERL='s/if content\.content_hash != v\.content_hash \|\| content\.total_size != size \{/if false {/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_a_comparison_reads_what_it_selected -- --exact"
PLACEHOLDER=0
