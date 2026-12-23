# The in-memory store does not compare the expected head when it makes the version (card FILES-SAFE).
# Rule: of two writes that name the same version as their start, one is refused.
DESCRIPTION="the in-memory commit ignores the expected head"
FILE="crates/ruum-core/src/blobs/memory.rs"
PERL='s/\.map\(\|h\| h\.version\.id\) != Some\(e\.version\)/.map(|h| h.version.id) != Some(e.version) \&\& false/'
TESTS="-p ruum-core --lib blobs::tests::a_commit_compares_the_expected_head -- --exact"
PLACEHOLDER=0
