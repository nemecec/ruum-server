# Rule: a comparison keeps its results per workspace (card DIFF-1).
DESCRIPTION="the kept results of a diff do not name the workspace"
FILE="crates/ruum-core/src/versions/diff.rs"
PERL='s/let key = \(chosen, forced\.is_some\(\), hashes, ctx\.tenant\);/let key = (chosen, forced.is_some(), hashes, TenantId(uuid::Uuid::nil()));/'
TESTS="-p ruum-core --lib blobs::conformance::memory_a_comparison_reads_what_it_selected -- --exact"
PLACEHOLDER=0
