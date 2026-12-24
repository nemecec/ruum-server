# Rule: a comparison keeps its results per workspace (Postgres store; card DIFF-1).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the kept results of a diff do not name the workspace (Postgres)"
FILE="crates/ruum-core/src/versions/diff.rs"
PERL='s/let key = \(chosen, forced\.is_some\(\), hashes, ctx\.tenant\);/let key = (chosen, forced.is_some(), hashes, TenantId(uuid::Uuid::nil()));/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_a_comparison_reads_what_it_selected -- --exact"
PLACEHOLDER=0
