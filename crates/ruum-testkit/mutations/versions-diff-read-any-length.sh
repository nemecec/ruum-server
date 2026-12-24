# Rule: the limit of bytes of a comparison holds while it reads (card DIFF-1).
DESCRIPTION="a diff reads more bytes than the version has"
FILE="crates/ruum-core/src/versions/diff.rs"
PERL='s/if \(out\.len\(\) \+ part\.len\(\)\) as u64 > expected \{/if false {/'
TESTS="-p ruum-core --lib blobs::conformance::memory_a_comparison_reads_what_it_selected -- --exact"
PLACEHOLDER=0
